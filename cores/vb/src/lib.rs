//! Nintendo Virtual Boy. The host sees the left eye, while both eyes have
//! independently addressable front and back buffers on the guest bus.

mod cpu;
mod hardware;
mod vip;
mod vsu;

use cpu::Cpu;
use hardware::Hardware;
use retro::Machine;
use savestate::{State, state};
use std::sync::Arc;
use vip::Vip;
use vsu::Vsu;

pub const WIDTH: usize = 384;
pub const HEIGHT: usize = 224;
const MAGIC: &[u8] = b"SOLVB\0\0\x01";
const CPU_HZ: u32 = 20_000_000;
const FRAME_CYCLES: u32 = CPU_HZ / 50;
const QUANTUM: u32 = 80;
const SRAM_SIZE: usize = 8192;

#[derive(Clone)]
pub struct VirtualBoy {
    image: Arc<[u8]>,
    image_id: u64,
    ram: Vec<u8>,
    sram: Vec<u8>,
    cpu: Cpu,
    hw: Hardware,
    vip: Vip,
    vsu: Vsu,
    delay: u32,
    pixels: Vec<u16>,
    audio: Vec<i16>,
}

state!(VirtualBoy {
    ram,
    sram,
    cpu,
    hw,
    vip,
    vsu,
    delay,
    pixels
});

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

impl VirtualBoy {
    /// Raw cartridge image. Reset is code at the last 16 bytes, not a pointer.
    pub fn new(image: &[u8]) -> Result<Self, String> {
        if !image.len().is_power_of_two() || !(1024..=0x1000000).contains(&image.len()) {
            return Err("expected a power-of-two Virtual Boy ROM (1 KiB to 16 MiB)".into());
        }
        let reset = &image[image.len() - 16..];
        if reset == [0; 16] || reset == [0xff; 16] {
            return Err("empty Virtual Boy reset vector".into());
        }
        Ok(Self {
            image: Arc::from(image),
            image_id: checksum(image),
            ram: vec![0; 65536],
            sram: vec![0; SRAM_SIZE],
            cpu: Cpu::new(),
            hw: Hardware::new(),
            vip: Vip::new(),
            vsu: Vsu::default(),
            delay: 0,
            pixels: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(1920),
        })
    }

    /// The external bus decodes 27 address bits. Halfword and word accesses
    /// align down, including the two halfword transfers in a word access.
    fn read8(&self, addr: u32) -> u8 {
        match (addr >> 24) & 7 {
            0 => (self.vip.read(addr) >> (8 * (addr & 1))) as u8,
            2 if addr & 3 == 0 => self.hw.read(addr as u8),
            5 => self.ram[addr as u16 as usize],
            6 => self.sram[addr as usize & (SRAM_SIZE - 1)],
            7 => self.image[addr as usize & (self.image.len() - 1)],
            _ => 0,
        }
    }

    fn read16(&self, addr: u32) -> u16 {
        let a = addr & !1;
        match (a >> 24) & 7 {
            0 => self.vip.read(a),
            7 => {
                let i = a as usize & (self.image.len() - 1);
                u16::from_le_bytes([self.image[i], self.image[i + 1]])
            }
            _ => u16::from_le_bytes([self.read8(a), self.read8(a + 1)]),
        }
    }

    fn read32(&self, addr: u32) -> u32 {
        let a = addr & !3;
        u32::from(self.read16(a)) | (u32::from(self.read16(a + 2)) << 16)
    }

    fn write8(&mut self, addr: u32, value: u32) {
        let byte = value as u8;
        match (addr >> 24) & 7 {
            0 => self.vip.write_byte(addr, value as u16),
            1 if addr & 3 == 0 => self.vsu.write(addr, byte),
            2 if addr & 3 == 0 => self.hw.write(addr as u8, byte),
            5 => self.ram[addr as u16 as usize] = byte,
            6 => self.sram[addr as usize & (SRAM_SIZE - 1)] = byte,
            _ => (),
        }
    }

    fn write16(&mut self, addr: u32, value: u16) {
        let a = addr & !1;
        if (a >> 24) & 7 == 0 {
            self.vip.write(a, value);
        } else {
            self.write8(a, u32::from(value));
            self.write8(a + 1, u32::from(value >> 8));
        }
    }

    fn write32(&mut self, addr: u32, value: u32) {
        let a = addr & !3;
        self.write16(a, value as u16);
        self.write16(a + 2, (value >> 16) as u16);
    }
}

impl Machine for VirtualBoy {
    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }
    fn frame_hz(&self) -> f64 {
        50.0
    }
    fn pixels(&self) -> &[u16] {
        &self.pixels
    }
    fn audio(&self) -> &[i16] {
        &self.audio
    }
    fn fault(&self) -> Option<String> {
        self.cpu.fault()
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.hw.set_pad(pads[0]);
        self.audio.clear();
        // Advance peripheral events every 4 us, even during HALT. Charge
        // overrun of the last instruction to the following time slice.
        let mut sample = 0;
        for t in (0..FRAME_CYCLES).step_by(QUANTUM as usize) {
            self.vip.tick(t, &mut self.pixels);
            if self.vip.irq() {
                self.cpu.interrupt(4);
            } else if self.hw.irq() {
                self.cpu.interrupt(1);
            }
            while self.delay < QUANTUM && !self.cpu.halted {
                self.delay += self.step();
            }
            self.delay = self.delay.saturating_sub(QUANTUM);
            self.hw.tick(QUANTUM);
            self.vsu.tick(QUANTUM);
            sample += QUANTUM * 48000;
            if sample >= CPU_HZ {
                sample -= CPU_HZ;
                self.audio.extend(self.vsu.output());
            }
        }
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(520_000);
        out.extend_from_slice(MAGIC);
        self.image_id.save(&mut out);
        self.save(&mut out);
        checksum(&out).save(&mut out);
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let bad = "invalid Virtual Boy state";
        if !(24..=520_000).contains(&data.len()) || !data.starts_with(MAGIC) {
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
            return Err("Virtual Boy state belongs to another cartridge".into());
        }
        let mut restored = self.clone();
        restored.load(&mut input).map_err(|_| bad)?;
        if !input.is_empty()
            || restored.delay >= QUANTUM
            || !restored.cpu.valid()
            || !restored.vip.valid()
            || !restored.vsu.valid()
            || !restored.hw.valid()
        {
            return Err(bad.into());
        }
        restored.audio.clear();
        *self = restored;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.sram.clone())
    }
    fn load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() != SRAM_SIZE {
            return Err("Virtual Boy save RAM must be 8 KiB".into());
        }
        self.sram.copy_from_slice(data);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
