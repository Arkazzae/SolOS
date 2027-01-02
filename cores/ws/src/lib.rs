//! Bandai WonderSwan and WonderSwan Color. A raw cartridge enters through
//! its reset vector. The CPU, video and sound units share internal RAM.

mod cpu;
mod display;
mod sound;

use cpu::Cpu;
use retro::{Machine, pad};
use savestate::{State, state};
use sound::Sound;
use std::sync::Arc;

pub const WIDTH: usize = 224;
pub const HEIGHT: usize = 144;
const LINES: u8 = 159;
const MAGIC: &[u8] = b"SOLWS\x01";

#[derive(Clone)]
pub struct WonderSwan {
    rom: Arc<[u8]>,
    image_id: u64,
    color_model: bool,
    ram: Vec<u8>,
    battery: Vec<u8>,
    io: [u8; 256],
    sprites: [u8; 512],
    keys: u32,
    cpu: Cpu,
    delay: u32,
    sound: Sound,
    pixels: Vec<u16>,
    audio: Vec<i16>,
}
state!(WonderSwan {
    ram,
    battery,
    io,
    sprites,
    keys,
    cpu,
    delay,
    sound,
    pixels
});

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

fn word(buf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([buf[at], buf[at + 1]])
}

impl WonderSwan {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        if !(0x10000..=0x1000000).contains(&image.len()) || image.len() & 0xffff != 0 {
            return Err("expected a WonderSwan cartridge of 1–256 complete 64 KiB banks".into());
        }
        let header = &image[image.len() - 16..];
        if header[0] != 0xea || header[7] > 1 || header[10] > 9 || header[13] > 1 {
            return Err("invalid or unsupported WonderSwan cartridge footer".into());
        }
        let battery = match header[11] {
            0 => 0,
            1 | 2 => 32768,
            3..=5 => 16384 << header[11],
            0x10 | 0x20 | 0x50 => return Err("WonderSwan cartridge EEPROM is unsupported".into()),
            _ => return Err("unknown WonderSwan save memory type".into()),
        };
        // Mappers count from the top of the ROM. A 3 MiB image occupies
        // banks D0..FF, with the first MiB of the 4 MiB window unpopulated.
        let len = image.len().next_power_of_two();
        let mut rom = vec![0xff; len];
        rom[len - image.len()..].copy_from_slice(image);

        let color_model = header[7] == 1;
        let mut io = [0; 256];
        io[0x14] = 1;
        io[0x16] = LINES - 1;
        io[0x17] = LINES - 4;
        io[0x1c..0x20].copy_from_slice(&[0x20, 0x64, 0xa8, 0xfc]);
        io[0x91] = 0x8f;
        io[0xa0] = 0x81 | (header[12] & 12) | (header[7] << 1);
        io[0xc0..=0xc3].copy_from_slice(&[0x0f, 0, 0xff, 0xff]);
        Ok(Self {
            rom: rom.into(),
            image_id: checksum(image),
            color_model,
            ram: vec![0; if color_model { 65536 } else { 16384 }],
            battery: vec![0xff; battery],
            io,
            sprites: [0; 512],
            keys: 0,
            cpu: Cpu::reset(),
            delay: 0,
            sound: Sound::default(),
            pixels: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(8 * LINES as usize),
        })
    }

    fn color(&self) -> bool {
        self.color_model && self.io[0x60] & 0x80 != 0
    }

    fn battery_index(&self, addr: usize) -> usize {
        ((usize::from(self.io[0xc1]) << 16) | (addr & 0xffff)) & (self.battery.len() - 1)
    }

    fn read(&self, addr: usize) -> u8 {
        let addr = addr & 0xfffff;
        let bank = match addr >> 16 {
            0 => {
                return if addr < 0x4000 || self.color() {
                    self.ram[addr]
                } else {
                    0xff
                };
            }
            1 if self.battery.is_empty() => return 0xff,
            1 => return self.battery[self.battery_index(addr)],
            n @ 2..=3 => usize::from(self.io[0xc0 + n]),
            n => usize::from(self.io[0xc0]) * 16 + n,
        };
        self.rom[(bank * 65536 + (addr & 0xffff)) & (self.rom.len() - 1)]
    }

    fn write(&mut self, addr: usize, value: u8) {
        let addr = addr & 0xfffff;
        match addr >> 16 {
            0 if addr < 0x4000 || self.color() => self.ram[addr] = value,
            1 if !self.battery.is_empty() => {
                let index = self.battery_index(addr);
                self.battery[index] = value;
            }
            _ => {}
        }
    }

    fn read16(&self, addr: usize) -> u16 {
        u16::from_le_bytes([self.read(addr), self.read(addr + 1)])
    }

    fn write16(&mut self, addr: usize, value: u16) {
        self.write(addr, value as u8);
        self.write(addr + 1, (value >> 8) as u8);
    }

    fn keypad(&self) -> u8 {
        let selected = self.io[0xb5] & 0x70;
        let mut result = selected;
        for (row, buttons) in [
            (0x10, [pad::NORTH, pad::R1, pad::WEST, pad::L1]),
            (0x20, [pad::UP, pad::RIGHT, pad::DOWN, pad::LEFT]),
            (0x40, [0, pad::START, pad::SOUTH, pad::EAST]),
        ] {
            if selected & row != 0 {
                for (i, button) in buttons.iter().enumerate() {
                    if self.keys & button != 0 {
                        result |= 1 << i;
                    }
                }
            }
        }
        result
    }

    fn input(&self, port: u8) -> u8 {
        match port {
            0xb0 => self.io[0xb0] & 0xf8 | self.io[0xb4].checked_ilog2().unwrap_or(0) as u8,
            0xb5 => self.keypad(),
            0xb6 => 0,
            0xc4..=0xff => 0xff,
            _ => self.io[port as usize],
        }
    }

    fn output(&mut self, port: u8, value: u8) {
        let at = usize::from(port);
        match port {
            0x02 | 0x16 | 0x92..=0x93 | 0x96..=0x9b | 0xa8..=0xab | 0xb4 => {}
            0x40..=0x52 if !self.color() => {}
            0x48 => {
                self.io[at] = value & 0x40;
                if value & 0x80 != 0 {
                    self.dma();
                }
            }
            0x4a..=0x4c | 0x4e..=0x50 | 0x52 => self.set_sound_dma(at, value),
            0x60 if !self.color_model => {}
            0x8d => {
                self.io[at] = value & 31;
                self.sound.sweep = 0;
            }
            0x8e => {
                if value & 8 != 0 {
                    self.io[0x92..=0x93].fill(0);
                }
                self.io[at] = value & 0x17;
            }
            0x91 => self.io[at] = 0x80 | value & 15,
            0xa0 => self.io[at] = self.io[at] & 0x83 | value & 12,
            0xa4..=0xa7 => {
                self.io[at] = value;
                let base = at & !1;
                self.io.copy_within(base..base + 2, base + 4);
            }
            0xb6 => self.io[0xb4] &= !value,
            _ => self.io[at] = value,
        }
    }

    fn dma(&mut self) {
        let mut src =
            ((usize::from(self.io[0x42]) << 16) | usize::from(word(&self.io, 0x40))) & 0xffffe;
        let mut dst = word(&self.io, 0x44) & !1;
        let mut count = word(&self.io, 0x46) & !1;
        let step = if self.io[0x48] & 0x40 != 0 { -2 } else { 2 };
        let initial = count;
        while count > 0 {
            if src >> 16 == 1 || (src >= 0x20000 && self.io[0xa0] & 8 != 0) {
                break;
            }
            self.write16(dst as usize, self.read16(src));
            src = src.wrapping_add_signed(step) & 0xfffff;
            dst = dst.wrapping_add_signed(step as i16);
            count -= 2;
        }
        if initial > count {
            self.delay += 5 + u32::from(initial - count);
        }
        self.io[0x40..0x43].copy_from_slice(&(src as u32).to_le_bytes()[..3]);
        self.io[0x44..0x46].copy_from_slice(&dst.to_le_bytes());
        self.io[0x46..0x48].copy_from_slice(&count.to_le_bytes());
    }

    fn request(&mut self, bit: u8) {
        self.io[0xb4] |= self.io[0xb2] & bit;
    }

    fn timer(&mut self, vertical: bool) {
        let offset = if vertical { 2 } else { 0 };
        let at = 0xa8 + offset;
        let flags = self.io[0xa2] >> offset;
        let mut remaining = word(&self.io, at);
        if remaining == 1 {
            self.request(if vertical { 0x20 } else { 0x80 });
        }
        if flags & 1 != 0 && remaining != 0 {
            remaining -= 1;
            if remaining == 0 && flags & 2 != 0 {
                remaining = word(&self.io, at - 4);
            }
            self.io[at..at + 2].copy_from_slice(&remaining.to_le_bytes());
        }
    }
}

impl Machine for WonderSwan {
    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }

    fn frame_hz(&self) -> f64 {
        12000.0 / f64::from(LINES)
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        if pads[0] & !self.keys != 0 {
            self.request(2);
        }
        self.keys = pads[0];
        self.audio.clear();
        for line in 0..LINES {
            self.io[2] = line;
            if line == self.io[3] {
                self.request(0x10);
            }
            if line as usize == HEIGHT {
                self.request(0x40);
                self.timer(true);
                let table = usize::from(self.io[4] & if self.color() { 63 } else { 31 }) << 9;
                self.sprites.copy_from_slice(&self.ram[table..table + 512]);
            }
            // 3.072 MHz, 256 clocks per scanline and 64 clocks per output
            // sample. Carry instruction and DMA costs between time slices.
            for _ in 0..4 {
                while self.delay < 64 {
                    let cost = self.step();
                    self.delay += cost;
                }
                self.delay -= 64;
                self.sound_dma();
                self.audio
                    .extend(self.sound.sample(&mut self.io, &self.ram));
            }
            if (line as usize) < HEIGHT {
                self.render_line(line);
            }
            self.timer(false);
        }
    }

    fn pixels(&self) -> &[u16] {
        &self.pixels
    }

    fn audio(&self) -> &[i16] {
        &self.audio
    }

    fn fault(&self) -> Option<String> {
        self.cpu
            .fault
            .map(|(at, op)| format!("unsupported V30MZ opcode {op:02X} at {at:05X}"))
    }

    fn sram(&self) -> Option<Vec<u8>> {
        (!self.battery.is_empty()).then(|| self.battery.clone())
    }

    fn load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        if self.battery.is_empty() || data.len() != self.battery.len() {
            return Err("incorrect WonderSwan SRAM size".into());
        }
        self.battery.copy_from_slice(data);
        Ok(())
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.ram.len() + self.battery.len() + 68000);
        out.extend_from_slice(MAGIC);
        self.image_id.save(&mut out);
        self.save(&mut out);
        checksum(&out).save(&mut out);
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let bad = "invalid WonderSwan state";
        if !(22..=700000).contains(&data.len()) || !data.starts_with(MAGIC) {
            return Err(bad.into());
        }
        let (body, sum) = data.split_at(data.len() - 8);
        if checksum(body).to_le_bytes() != sum {
            return Err(bad.into());
        }
        let mut input = &body[MAGIC.len()..];
        let mut id = 0u64;
        id.load(&mut input).map_err(|_| bad)?;
        if id != self.image_id {
            return Err("WonderSwan state belongs to another cartridge".into());
        }
        let mut restored = self.clone();
        restored.load(&mut input).map_err(|_| bad)?;
        if !input.is_empty() || restored.delay > 65700 || !restored.sound.valid() {
            return Err(bad.into());
        }
        restored.audio.clear();
        *self = restored;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
