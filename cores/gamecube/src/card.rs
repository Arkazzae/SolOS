//! Nintendo memory cards in the two slots, on EXI channels 0 and 1 (chip
//! select 0): a flash chip addressed by 512-byte pages in 8 KiB blocks,
//! following Dolphin's EXI_DeviceMemoryCard.cpp. The card's bytes come from
//! and go back to the host, which keeps them as a file; they are not part of
//! save states, so loading a state never takes a save away.
//!
//! A new card is formatted as the console's own format routine leaves it
//! (Dolphin's GCMemcard::Format): a header with the size and a serial made
//! from the console's flash ID, two empty directories and two empty block
//! maps, so a game can save to it at once.

use crate::GameCube;
use std::fmt;

pub const BLOCK: usize = 0x2000;
/// A 251-block card: 16 Mbit, 2 MiB.
pub const MBIT_251: u16 = 16;
/// Nintendo's own cards answer this to Read ID.
const CARD_ID: u16 = 0xc221;
const BUSY: u8 = 0x80;
const UNLOCKED: u8 = 0x40;
const READY: u8 = 0x01;
const PROGRAM_ERROR: u8 = 0x08;
const ERASE_ERROR: u8 = 0x10;
/// CPU clocks an erase or a page program takes (Dolphin's figure).
const PROGRAM_CLOCKS: u64 = 5000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CardError {
    Size(usize),
    Slot(usize),
}

impl fmt::Display for CardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Size(size) => write!(f, "a memory card is 512 KiB to 16 MiB, a power of two, not {size} bytes"),
            Self::Slot(slot) => write!(f, "there is no memory card slot {slot}"),
        }
    }
}

impl std::error::Error for CardError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemoryCard {
    data: Vec<u8>,
    command: u8,
    position: u32,
    address: u32,
    status: u8,
    interrupt_switch: bool,
    interrupt: bool,
    buffer: [u8; 128],
    busy_clocks: u64,
    changed: bool,
}

impl MemoryCard {
    pub fn new(data: Vec<u8>) -> Result<MemoryCard, CardError> {
        let size = data.len();
        if !size.is_power_of_two() || !(0x8_0000..=0x100_0000).contains(&size) {
            return Err(CardError::Size(size));
        }
        Ok(MemoryCard {
            data,
            command: 0,
            position: 0,
            address: 0,
            status: BUSY | UNLOCKED | READY,
            interrupt_switch: false,
            interrupt: false,
            buffer: [0; 128],
            busy_clocks: 0,
            changed: false,
        })
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// The size code of Get ID: megabits (4 for 59 blocks, 16 for 251).
    fn size_code(&self) -> u32 {
        (self.data.len() / (1 << 17)) as u32
    }

    fn mask(&self) -> u32 {
        self.data.len() as u32 - 1
    }

    /// Chip select: a command starts when the card is selected and erases
    /// and programs happen when it is released.
    pub(crate) fn select(&mut self, selected: bool) {
        if selected {
            self.position = 0;
            return;
        }
        match self.command {
            0xf1 if self.position > 2 => {
                let start = (self.address & self.mask()) as usize & !(BLOCK - 1);
                self.data[start..start + BLOCK].fill(0xff);
                self.changed = true;
                self.status = (self.status | BUSY) & !READY;
                self.busy_clocks = PROGRAM_CLOCKS;
            }
            0xf4 if self.position > 2 => {
                self.data.fill(0xff);
                self.changed = true;
                self.status &= !BUSY;
            }
            0xf2 if self.position >= 5 => {
                let count = self.position - 5;
                self.status &= !BUSY;
                for i in 0..count {
                    let at = (self.address & self.mask()) as usize;
                    self.data[at] = self.buffer[(i & 127) as usize];
                    self.address = (self.address & !0x1ff) | (self.address.wrapping_add(1) & 0x1ff);
                }
                self.changed |= count != 0;
                self.busy_clocks = PROGRAM_CLOCKS;
            }
            _ => {}
        }
    }

    /// One byte each way while selected.
    pub(crate) fn transfer(&mut self, input: u8) -> u8 {
        let position = self.position;
        self.position = position.wrapping_add(1);
        if position == 0 {
            self.command = input;
            if input == 0x89 {
                self.status = (self.status & !(PROGRAM_ERROR | ERASE_ERROR)) | READY;
                self.interrupt = false;
                self.position = 0;
            }
            return 0xff;
        }
        let address_byte = |address: &mut u32| match position {
            1 => *address = u32::from(input) << 17,
            2 => *address |= u32::from(input) << 9,
            3 => *address |= u32::from(input & 3) << 7,
            4 => *address |= u32::from(input & 0x7f),
            _ => {}
        };
        match self.command {
            // Get ID: a dummy cycle, then the size code.
            0x00 => {
                if position == 1 {
                    0x80
                } else {
                    (self.size_code() >> (24 - ((position - 2) & 3) * 8)) as u8
                }
            }
            0x52 => {
                address_byte(&mut self.address);
                if position == 1 {
                    return 0xff;
                }
                let byte = self.data[(self.address & self.mask()) as usize];
                // From the ninth byte the address moves on, within its page.
                if position >= 9 {
                    self.address = (self.address & !0x1ff) | (self.address.wrapping_add(1) & 0x1ff);
                }
                byte
            }
            0x83 => self.status,
            0x85 => {
                if position == 1 || position & 1 == 0 {
                    (CARD_ID >> 8) as u8
                } else {
                    CARD_ID as u8
                }
            }
            0xf1 => {
                if position <= 2 {
                    address_byte(&mut self.address);
                }
                0xff
            }
            0x81 => {
                if position == 1 {
                    self.interrupt_switch = input != 0;
                }
                0xff
            }
            0xf2 => {
                address_byte(&mut self.address);
                if position >= 5 {
                    self.buffer[((position - 5) & 127) as usize] = input;
                }
                0xff
            }
            _ => 0xff,
        }
    }

    /// DMA after a read or program command: whole pages at the address
    /// the command set.
    pub(crate) fn dma(&mut self, ram: &mut [u8], write: bool) {
        let at = (self.address & self.mask()) as usize;
        let end = (at + ram.len()).min(self.data.len());
        let count = end - at;
        if write {
            self.data[at..end].copy_from_slice(&ram[..count]);
            self.changed = true;
        } else {
            ram[..count].copy_from_slice(&self.data[at..end]);
        }
    }

    /// Clocks until a transfer in progress ends (0 when none is).
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn busy_clocks(&self) -> u64 {
        self.busy_clocks
    }

    /// Returns true when a program or erase finishes and the card wants
    /// its interrupt.
    pub(crate) fn tick(&mut self, cycles: u64) -> bool {
        if self.busy_clocks == 0 {
            return false;
        }
        self.busy_clocks = self.busy_clocks.saturating_sub(cycles);
        if self.busy_clocks != 0 {
            return false;
        }
        self.status = (self.status | READY) & !BUSY;
        self.interrupt = true;
        self.interrupt_switch
    }

    /// The flash ID the console must hold in SRAM for this card's serial,
    /// so the card counts as formatted on this console (Dolphin's
    /// SetCardFlashID).
    pub(crate) fn flash_id(&self) -> [u8; 12] {
        let mut seed = u64::from_be_bytes(self.data[12..20].try_into().unwrap());
        let mut id = [0u8; 12];
        for (i, byte) in id.iter_mut().enumerate() {
            seed = (seed.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039)) >> 16;
            *byte = self.data[i].wrapping_sub(seed as u8);
            seed = ((seed.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039)) >> 16) & 0x7fff;
        }
        id
    }
}

/// A new, formatted card of `size_mbits` megabits (16 for 251 blocks),
/// serial from an all-zero flash ID and format time `time`.
pub fn format(size_mbits: u16, time: u64) -> Vec<u8> {
    let blocks = usize::from(size_mbits) * 16;
    let mut card = vec![0xff; blocks * BLOCK];
    // Header: serial, format time, RTC bias, language, DTV status, device,
    // size and encoding, then checksums of the first 0x1fc bytes.
    let mut seed = time;
    for i in 0..12 {
        seed = (seed.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039)) >> 16;
        card[i] = seed as u8;
        seed = ((seed.wrapping_mul(0x41c6_4e6d).wrapping_add(0x3039)) >> 16) & 0x7fff;
    }
    card[12..20].copy_from_slice(&time.to_be_bytes());
    card[20..34].fill(0);
    card[34..36].copy_from_slice(&size_mbits.to_be_bytes());
    card[36..38].fill(0);
    let (sum, inverse) = checksums(&card[..0x1fc]);
    card[0x1fc..0x1fe].copy_from_slice(&sum.to_be_bytes());
    card[0x1fe..0x200].copy_from_slice(&inverse.to_be_bytes());
    // Two empty directories: update counter 0, checksums over the rest.
    for block in [1, 2] {
        let dir = &mut card[block * BLOCK..(block + 1) * BLOCK];
        dir[0x1ffa..0x1ffc].fill(0);
        let (sum, inverse) = checksums(&dir[..0x1ffc]);
        dir[0x1ffc..0x1ffe].copy_from_slice(&sum.to_be_bytes());
        dir[0x1ffe..].copy_from_slice(&inverse.to_be_bytes());
    }
    // Two empty block maps: all blocks after the five system ones free,
    // the last one allocated being 4.
    for block in [3, 4] {
        let map = &mut card[block * BLOCK..(block + 1) * BLOCK];
        map.fill(0);
        map[6..8].copy_from_slice(&(blocks as u16 - 5).to_be_bytes());
        map[8..10].copy_from_slice(&4u16.to_be_bytes());
        let (sum, inverse) = checksums(&map[4..]);
        map[0..2].copy_from_slice(&sum.to_be_bytes());
        map[2..4].copy_from_slice(&inverse.to_be_bytes());
    }
    card
}

/// The card format's checksums: the sum of its big-endian words and of
/// their complements, 0xffff read as 0.
fn checksums(data: &[u8]) -> (u16, u16) {
    let (mut sum, mut inverse) = (0u16, 0u16);
    for word in data.chunks_exact(2) {
        let word = u16::from_be_bytes([word[0], word[1]]);
        sum = sum.wrapping_add(word);
        inverse = inverse.wrapping_add(!word);
    }
    let fix = |value: u16| if value == 0xffff { 0 } else { value };
    (fix(sum), fix(inverse))
}

impl GameCube {
    /// Puts a card in slot 0 (A) or 1 (B), or takes it out with `None`.
    pub fn set_memory_card(&mut self, slot: usize, data: Option<Vec<u8>>) -> Result<(), CardError> {
        if slot > 1 {
            return Err(CardError::Slot(slot));
        }
        let card = data.map(MemoryCard::new).transpose()?;
        self.memory.devices.set_card(slot, card);
        Ok(())
    }

    pub fn memory_card(&self, slot: usize) -> Option<&[u8]> {
        self.memory.devices.card(slot).map(MemoryCard::data)
    }

    /// Whether the game wrote to the card since the last call, so the host
    /// knows when to keep it.
    pub fn take_memory_card_changed(&mut self, slot: usize) -> bool {
        self.memory.devices.card_mut(slot).is_some_and(|card| std::mem::take(&mut card.changed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_formatted_card_has_valid_checksums_and_free_blocks() {
        let card = format(MBIT_251, 0x1234_5678);
        assert_eq!(card.len(), 2 << 20);
        let word = |at: usize| u16::from_be_bytes([card[at], card[at + 1]]);
        assert_eq!(checksums(&card[..0x1fc]), (word(0x1fc), word(0x1fe)));
        // An empty directory's sums are 0xf003 and 0 (Dolphin's Directory()).
        assert_eq!((word(BLOCK + 0x1ffc), word(BLOCK + 0x1ffe)), (0xf003, 0));
        assert_eq!(word(3 * BLOCK + 6), 251);
        assert_eq!(word(34), MBIT_251);
        // The serial gives back the all-zero flash ID it was made from.
        assert_eq!(MemoryCard::new(card).unwrap().flash_id(), [0; 12]);
    }

    #[test]
    fn get_id_read_array_and_page_program() {
        let mut card = MemoryCard::new(format(MBIT_251, 0)).unwrap();
        card.select(true);
        let id: Vec<u8> = [0u8, 0, 0, 0, 0, 0].iter().map(|&b| card.transfer(b)).collect();
        assert_eq!(id, [0xff, 0x80, 0, 0, 0, 0x10]);
        card.select(false);
        // Program three bytes at 0x6000 (block 3, page 0).
        card.select(true);
        for byte in [0xf2, 0x00, 0x30, 0x00, 0x00, 1, 2, 3] {
            card.transfer(byte);
        }
        card.select(false);
        assert!(!card.tick(PROGRAM_CLOCKS - 1));
        card.tick(1);
        assert_eq!(&card.data()[0x6000..0x6003], &[1, 2, 3]);
        assert!(card.changed);
        // Read them back: command, four address bytes, four dummy bytes.
        card.select(true);
        let reply: Vec<u8> = [0x52u8, 0x00, 0x30, 0x00, 0x00, 0, 0, 0, 0, 0, 0, 0]
            .iter()
            .map(|&b| card.transfer(b))
            .collect();
        assert_eq!(&reply[9..], &[1, 2, 3]);
    }
}
