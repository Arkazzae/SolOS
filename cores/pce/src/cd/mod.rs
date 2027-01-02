//! PC Engine CD interface unit. One cooked data track starts at logical
//! sector 0. The immutable sectors are shared across clones and omitted
//! from snapshots, which carry the disc's fingerprint in the outer header.
mod adpcm;
mod boot;
#[cfg(test)]
mod tests;

use adpcm::Adpcm;
pub(super) use boot::boot_card;
use savestate::state;
use std::ops::Deref;
use std::sync::Arc;

const SECTOR: usize = 2048;
const MASTER: u32 = crate::psg::CLOCK * 6;
const SECTOR_CLOCKS: u32 = MASTER / 75;

// SCSI BSY, REQ, MSG, C/D and I/O in the high five bits of $1800.
const FREE: u8 = 0;
const WAIT: u8 = 0x80;
const COMMAND: u8 = 0xd0;
const DATA: u8 = 0xc8;
const STATUS: u8 = 0xd8;
const MESSAGE: u8 = 0xf8;
const REQ: u8 = 0x40;
const ACK: u8 = 0x80;
const READY: u8 = 0x40;
const DONE: u8 = 0x20;

#[derive(Clone, Default)]
struct Bus {
    phase: u8,
    control: u8,
    acknowledged: bool,
    reset: bool,
    latch: u8,
    packet: [u8; 10],
    sent: u8,
    status: u8,
    sense: u8,
    response: [u8; 18],
    length: u8,
    offset: u16,
    lba: u32,
    sectors: u16,
    // The following sector can arrive while the host is taking this one.
    deadline: u32,
}

state!(Bus {
    phase,
    control,
    acknowledged,
    reset,
    latch,
    packet,
    sent,
    status,
    sense,
    response,
    length,
    offset,
    lba,
    sectors,
    deadline
});

fn msf(sector: u32) -> [u8; 3] {
    let bcd = |n: u32| (((n / 10) << 4) | (n % 10)) as u8;
    [bcd(sector / 4500), bcd(sector / 75 % 60), bcd(sector % 75)]
}

impl Bus {
    fn command_len(&self) -> u8 {
        if self.packet[0] < 0x20 { 6 } else { 10 }
    }

    fn validate(&self, sectors: u32) -> bool {
        if !matches!(self.phase, FREE | COMMAND | WAIT | DATA | STATUS | MESSAGE)
            || (self.reset && self.phase != FREE)
            || (self.acknowledged && (self.control & ACK == 0 || self.phase & REQ == 0))
            || self.sent > self.command_len()
            || (self.phase == COMMAND && self.sent >= self.command_len())
            || self.deadline > SECTOR_CLOCKS
            || self.lba > sectors
            || self.sectors > 256
            || u32::from(self.sectors) > sectors - self.lba
            || usize::from(self.length) > self.response.len()
        {
            return false;
        }
        match self.phase {
            WAIT => self.deadline != 0 && self.sectors != 0 && self.length == 0 && self.offset == 0,
            DATA if self.length != 0 => self.offset < u16::from(self.length) && self.sectors == 0,
            DATA => self.sectors != 0 && usize::from(self.offset) < SECTOR,
            _ => self.sectors == 0 && self.offset == 0,
        }
    }

    fn flags(&self) -> u8 {
        match self.phase {
            DATA => READY,
            STATUS | MESSAGE => DONE,
            _ => 0,
        }
    }

    fn data(&self, image: &[u8]) -> u8 {
        match self.phase {
            DATA if self.length != 0 => self.response[usize::from(self.offset)],
            DATA => image[self.lba as usize * SECTOR + usize::from(self.offset)],
            STATUS => self.status,
            MESSAGE => 0,
            _ => self.latch,
        }
    }

    fn finish(&mut self, status: u8) {
        self.status = status;
        self.offset = 0;
        self.phase = STATUS;
        self.deadline = 0;
        self.sectors = 0;
    }

    fn reject(&mut self, code: u8) {
        self.sense = code;
        self.finish(2); // CHECK CONDITION
    }

    fn execute(&mut self, end: u32) {
        let c = self.packet;
        let lba = u32::from_be_bytes([0, c[1] & 31, c[2], c[3]]);
        match c[0] {
            0 => self.finish(0), // TEST UNIT READY
            3 => {
                self.response[0] = 0x70;
                self.response[2] = if self.sense == 0 { 0 } else { 5 }; // ILLEGAL REQUEST
                self.response[7] = 10;
                self.response[12] = self.sense;
                self.sense = 0;
                self.length = c[4].min(18);
                if self.length == 0 {
                    self.finish(0);
                } else {
                    self.phase = DATA;
                }
            }
            8 => {
                let count = if c[4] == 0 { 256 } else { u16::from(c[4]) };
                if lba + u32::from(count) > end {
                    return self.reject(0x21);
                }
                self.lba = lba;
                self.sectors = count;
                self.phase = WAIT;
                self.deadline = SECTOR_CLOCKS;
            }
            0x0b if lba < end => {
                self.lba = lba;
                self.finish(0);
            }
            0x0b => self.reject(0x21),
            0xdd => {
                // SUBCHANNEL Q for the current position in track 1.
                self.response[..4].copy_from_slice(&[3, 0x41, 1, 1]);
                self.response[4..7].copy_from_slice(&msf(self.lba));
                self.response[7..10].copy_from_slice(&msf(self.lba + 150));
                self.length = 10;
                self.phase = DATA;
            }
            0xde => {
                match (c[1], c[2]) {
                    (0, _) => self.response[..2].copy_from_slice(&[1, 1]),
                    (1, _) => self.response[..3].copy_from_slice(&msf(end + 150)),
                    (2, 1) => self.response[..4].copy_from_slice(&[0, 2, 0, 4]),
                    (2, 0xaa) => self.response[..3].copy_from_slice(&msf(end + 150)),
                    _ => return self.reject(0x24),
                }
                self.length = 4;
                self.phase = DATA;
            }
            _ => self.reject(0x20),
        }
    }

    fn ready(&mut self) {
        self.phase = DATA;
        self.deadline = SECTOR_CLOCKS;
    }

    fn advance(&mut self) {
        self.offset += 1;
        if self.length != 0 {
            if self.offset == u16::from(self.length) {
                self.finish(0);
            }
        } else if usize::from(self.offset) == SECTOR {
            self.offset = 0;
            self.lba += 1;
            self.sectors -= 1;
            if self.sectors == 0 {
                self.finish(0);
            } else if self.deadline == 0 {
                self.ready();
            } else {
                self.phase = WAIT;
            }
        }
    }

    fn control(&mut self, value: u8, end: u32) {
        if self.control & ACK == 0 && value & ACK != 0 && self.phase & REQ != 0 {
            self.acknowledged = true;
            if self.phase == COMMAND {
                self.packet[usize::from(self.sent)] = self.latch;
            }
        }
        self.control = value;
        if self.acknowledged && value & ACK == 0 {
            self.acknowledged = false;
            match self.phase {
                COMMAND => {
                    self.sent += 1;
                    if self.sent == self.command_len() {
                        self.execute(end);
                    }
                }
                DATA => self.advance(),
                STATUS => self.phase = MESSAGE,
                MESSAGE => self.phase = FREE,
                _ => {}
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Drive {
    image: Arc<dyn Deref<Target = [u8]> + Send + Sync>,
    ram: Vec<u8>,
    pub(super) backup: Vec<u8>,
    unlocked: bool,
    bus: Bus,
    adpcm: Adpcm,
    dma: u8,
    dma_clocks: u32,
}

state!(Drive { ram, backup, unlocked, bus, adpcm, dma, dma_clocks });

// Approximate the transfer time separately from the 75 Hz sector cadence.
const DMA_CLOCKS: u32 = 96;

impl Drive {
    pub(super) fn new(image: Arc<dyn Deref<Target = [u8]> + Send + Sync>) -> Self {
        Self {
            image,
            ram: vec![0; 256 * 1024],
            backup: vec![0; 2048],
            unlocked: false,
            bus: Bus::default(),
            adpcm: Adpcm::new(),
            dma: 0,
            dma_clocks: 0,
        }
    }

    pub(super) fn reset(&self) -> Self {
        Self { backup: self.backup.clone(), ..Self::new(self.image.clone()) }
    }

    pub(super) fn validate(&self) -> bool {
        self.bus.validate((self.image.len() / SECTOR) as u32)
            && self.adpcm.validate()
            && self.dma_clocks < DMA_CLOCKS
            && self.dma <= 3
    }

    pub(super) fn read_ram(&self, address: u32) -> u8 {
        if address >> 13 == 0xf7 {
            if self.unlocked { self.backup[address as usize & 0x7ff] } else { 0xff }
        } else {
            self.ram[address as usize - (0x68 << 13)]
        }
    }

    pub(super) fn write_ram(&mut self, address: u32, value: u8) {
        if address >> 13 == 0xf7 {
            if self.unlocked {
                self.backup[address as usize & 0x7ff] = value;
            }
        } else {
            self.ram[address as usize - (0x68 << 13)] = value;
        }
    }

    pub(super) fn irq(&self) -> bool {
        (self.bus.flags() | self.adpcm.flags()) & self.bus.control != 0
    }

    pub(super) fn sample(&self) -> i32 {
        self.adpcm.sample()
    }

    pub(super) fn tick(&mut self, clocks: u32) -> Option<i32> {
        if self.bus.deadline != 0 {
            self.bus.deadline = self.bus.deadline.saturating_sub(clocks);
            if self.bus.deadline == 0 && self.bus.phase == WAIT {
                self.bus.ready();
            }
        }
        if self.dma != 0 && self.bus.phase == DATA && self.bus.control & ACK == 0 {
            self.dma_clocks += clocks;
            if self.dma_clocks >= DMA_CLOCKS {
                self.dma_clocks -= DMA_CLOCKS;
                self.adpcm.push(self.bus.data(&self.image));
                self.bus.advance();
                if self.bus.phase == STATUS {
                    self.dma = 0;
                }
            }
        }
        self.adpcm.tick(clocks)
    }

    pub(super) fn read(&mut self, addr: u16) -> u8 {
        let bus = &mut self.bus;
        match addr {
            0x1800 if bus.control & ACK != 0 => bus.phase & !REQ,
            0x1800 => bus.phase,
            0x1801 => bus.data(&self.image),
            0x1802 => bus.control,
            0x1803 => {
                self.unlocked = false;
                bus.flags() | self.adpcm.flags() | 1
            }
            0x1804 => u8::from(bus.reset) << 1,
            0x1805 | 0x1806 => 0, // no CD-DA tracks
            0x1808 => {
                let value = bus.data(&self.image);
                if bus.phase == DATA && bus.control & ACK == 0 {
                    bus.advance();
                }
                value
            }
            0x180b => self.dma,
            0x180a..=0x180f => self.adpcm.read(addr),
            0x18c1 | 0x18c5 => 0xaa,
            0x18c2 | 0x18c6 => 0x55,
            0x18c3 => 0,
            0x18c7 => 3,
            _ => 0xff,
        }
    }

    pub(super) fn write(&mut self, addr: u16, value: u8) {
        let bus = &mut self.bus;
        match addr {
            0x1800 if !bus.reset => {
                *bus = Bus { phase: COMMAND, control: bus.control, sense: bus.sense, lba: bus.lba, ..Bus::default() };
            }
            0x1801 => bus.latch = value,
            0x1802 => bus.control(value, (self.image.len() / SECTOR) as u32),
            0x1804 if value & 2 != 0 => {
                *bus = Bus { reset: true, ..Bus::default() };
                self.dma = 0;
            }
            0x1804 => bus.reset = false,
            0x1807 => self.unlocked = value & 0x80 != 0,
            0x180b => {
                self.dma = value & 3;
                self.dma_clocks = 0;
            }
            0x1808..=0x180f => self.adpcm.write(addr, value),
            _ => {}
        }
    }
}
