//! Cartridge address space and a small set of AES system call services.
//! https://wiki.neogeodev.org/index.php/Memory_mapped_registers
use super::{cart::Cart, sound::Sound, video::Video};
use m68k::{Bus, Cpu};
use retro::pad;
use savestate::state;
use std::sync::Arc;

pub fn buttons(bits: u32) -> u16 {
    [
        pad::UP,
        pad::DOWN,
        pad::LEFT,
        pad::RIGHT,
        pad::SOUTH,
        pad::EAST,
        pad::WEST,
        pad::NORTH,
        pad::START,
        pad::SELECT,
    ]
    .into_iter()
    .enumerate()
    .fold(0, |pins, (i, bit)| pins | (u16::from(bits & bit != 0) << i))
}

#[derive(Clone)]
pub struct Board {
    pub cart: Arc<Cart>,
    pub video: Video,
    pub sound: Sound,
    pub bank: u8,
    ram: Vec<u8>,
    pub card: Vec<u8>,
    card_unlock: [bool; 2],
    pub pads: [u16; 2],
    pub fault: Option<u32>,
}

state!(Board {
    video,
    sound,
    bank,
    ram,
    card,
    card_unlock,
    pads,
    fault
});

impl Board {
    pub fn new(cart: Cart) -> Self {
        let mut ram = vec![0; 65536];
        ram[0xfd80] = 0x80; // game owns VBlank
        ram[0xfd83] = 1; // US AES
        ram[0xfd94] = 1;
        ram[0xfd9a] = 1;
        ram[0xfdbe..0xfdc2].copy_from_slice(&0x10ff00u32.to_be_bytes());
        Self {
            cart: Arc::new(cart),
            video: Video::new(),
            sound: Sound::new(),
            bank: 0,
            ram,
            card: vec![0xff; 2048],
            card_unlock: [false; 2],
            pads: [0; 2],
            fault: None,
        }
    }

    fn switches(&self) -> u8 {
        ((self.pads[0] >> 8) | (self.pads[1] >> 6 & 12)) as u8
    }

    fn system_io(&mut self) {
        for (player, &pins) in self.pads.iter().enumerate() {
            let at = 0xfd94 + player * 6;
            let old = self.ram[at + 2];
            let current = pins as u8;
            let edge = current & !old;
            let timer = self.ram[at + 5].saturating_sub(1);
            let repeat = current != 0 && current == old && timer == 0;
            self.ram[at..at + 6].copy_from_slice(&[
                1,
                old,
                current,
                edge,
                if repeat { current } else { edge },
                if current != old {
                    16
                } else if repeat {
                    8
                } else {
                    timer
                },
            ]);
        }
        let status = self.switches();
        let change = status & !self.ram[0xfdac];
        for at in [0xfdac, 0xfedc] {
            self.ram[at..at + 2].copy_from_slice(&[status, change]);
        }
        let count = self.read32(0x10fe88);
        self.write32(0x10fe88, count.wrapping_add(1));
    }

    // SYSTEM_RETURN transfers control back to the USER jump table. On AES,
    // initialization is followed by an optional cartridge logo, then demo.
    pub fn next_request(&mut self, cpu: &mut Cpu) {
        self.ram[0xfdae] = if self.ram[0xfdae] == 0 && self.cart.program.get(0x114) == Some(&1) {
            1
        } else {
            2
        };
        cpu.a[7] = self.read32(0);
        cpu.pc = 0x122;
    }

    fn system_call(&mut self, pc: u32) -> u16 {
        const RTE: u16 = 0x4e73;
        const RTS: u16 = 0x4e75;
        match pc {
            0xc00438 => {
                self.video.write(12, 4);
                if self.ram[0xfee3] == 0 {
                    self.system_io();
                    self.messages();
                }
                return RTE;
            }
            0xc0043e => {
                self.video.write(12, 2);
                return RTE;
            }
            0xc0044a | 0xc004d4 => self.system_io(),
            0xc004c2 => self.video.clear_fix(),
            0xc004c8 => self.video.clear_sprites(),
            0xc004ce => self.messages(),
            _ => self.fault = Some(pc),
        }
        RTS
    }
}

impl Bus for Board {
    fn fetch16(&mut self, addr: u32) -> u16 {
        let pc = addr & 0xffffff;
        if pc >> 20 == 12 {
            self.system_call(pc)
        } else {
            self.read16(pc)
        }
    }

    fn read8(&mut self, addr: u32) -> u8 {
        let addr = addr & 0xffffff;
        let byte = |word: u16| word.to_be_bytes()[addr as usize & 1];
        match addr >> 20 {
            0 | 2 => self.cart.read(addr, self.bank),
            1 => self.ram[addr as u16 as usize],
            3 => match addr & 0xe0001 {
                0 => !(self.pads[0] as u8),
                0x20000 => self.sound.reply(),
                0x20001 => 0x3f,
                0x40000 => !(self.pads[1] as u8),
                0x80000 => !self.switches() & 15, // AES, inserted card
                0xc0000 => byte(self.video.read(addr)),
                _ => 0xff,
            },
            4..=7 => byte(self.video.palette[self.video.palette_index(addr)]),
            12 if addr == 0xc00400 => 0,
            12 if addr == 0xc00401 => 1,
            _ => 0xff,
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        let addr = addr & 0xffffff;
        match addr >> 20 {
            3 if addr & 0xe0000 == 0xc0000 => self.video.read(addr),
            4..=7 => self.video.palette[self.video.palette_index(addr)],
            8..=11 => 0xff00 | u16::from(self.card[(addr as usize >> 1) & 2047]),
            _ => u16::from_be_bytes([self.read8(addr), self.read8(addr + 1)]),
        }
    }

    fn write8(&mut self, addr: u32, data: u8) {
        let addr = addr & 0xffffff;
        match addr >> 20 {
            1 => self.ram[addr as u16 as usize] = data,
            2 if addr & 1 != 0 => self.bank = data & 7,
            3 => match addr & 0xe0001 {
                0x20000 => self.sound.command(data),
                0xa0001 => match addr & 31 {
                    1 | 17 => self.video.shadow = addr & 16 != 0,
                    5 | 21 => self.card_unlock[0] = addr & 16 == 0,
                    7 | 23 => self.card_unlock[1] = addr & 16 != 0,
                    15 | 31 => self.video.bank = addr & 16 != 0,
                    _ => {}
                },
                0xc0000 => self.video.write(addr, u16::from(data) * 0x101),
                _ => {}
            },
            4..=7 => {
                let i = self.video.palette_index(addr);
                let mut bytes = self.video.palette[i].to_be_bytes();
                bytes[addr as usize & 1] = data;
                self.video.palette[i] = u16::from_be_bytes(bytes);
            }
            _ => {}
        }
    }

    fn write16(&mut self, addr: u32, data: u16) {
        let addr = addr & 0xffffff;
        match addr >> 20 {
            3 if addr & 0xe0000 == 0xc0000 => self.video.write(addr, data),
            4..=7 => {
                let i = self.video.palette_index(addr);
                self.video.palette[i] = data;
            }
            8..=11 if self.card_unlock == [true; 2] => {
                self.card[(addr as usize >> 1) & 2047] = data as u8;
            }
            _ => {
                self.write8(addr, (data >> 8) as u8);
                self.write8(addr + 1, data as u8);
            }
        }
    }
}
