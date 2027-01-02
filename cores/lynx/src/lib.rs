//! Atari Lynx emulation for BLL RAM executables.
//! CPU accesses use MAPCTL, while both DMA engines always see 64 KiB of RAM.

mod cpu;
mod mikey;
mod suzy;

use cpu::Cpu;
use mikey::Mikey;
use retro::Machine;
use savestate::{State, state};
use suzy::Suzy;

pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 102;
const MAGIC: &[u8] = b"SOLLYNX\x01";

#[derive(Clone)]
pub struct Lynx {
    image_id: u64,
    ram: Vec<u8>,
    map: u8,
    cpu: Cpu,
    mikey: Mikey,
    suzy: Suzy,
    delay: u32,
    sample_phase: u32,
    pixels: Vec<u16>,
    audio: Vec<i16>,
}

state!(Lynx {
    ram,
    map,
    cpu,
    mikey,
    suzy,
    delay,
    sample_phase,
    pixels
});

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100000001b3)
    })
}

impl Lynx {
    /// BLL uses big endian fields and counts the ten header bytes in the length.
    /// The load address is also the first instruction of the program.
    pub fn new(image: &[u8]) -> Result<Self, String> {
        if image.len() <= 10 || image[..2] != [0x80, 8] || &image[6..10] != b"BS93" {
            return Err("expected a Lynx BLL executable (BS93 header)".into());
        }
        let start = u16::from_be_bytes([image[2], image[3]]);
        let size = usize::from(u16::from_be_bytes([image[4], image[5]]));
        let base = usize::from(start);
        if size != image.len() || base + size - 10 > 0x10000 || start >= 0xfc00 {
            return Err("invalid Lynx BLL load address or length".into());
        }
        let mut ram = vec![0; 65536];
        ram[base..base + size - 10].copy_from_slice(&image[10..]);
        Ok(Self {
            image_id: checksum(image),
            ram,
            map: 0x0c, // program RAM, including its own vectors
            cpu: Cpu::new(start),
            mikey: Mikey::new(),
            suzy: Suzy::new(),
            delay: 0,
            sample_phase: 0,
            pixels: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(1600),
        })
    }

    fn read(&self, addr: u16) -> u8 {
        match addr {
            0xfc00..=0xfcff if self.map & 1 == 0 => self.suzy.read(addr as u8),
            0xfd00..=0xfdff if self.map & 2 == 0 => self.mikey.read(addr as u8),
            0xfff9 => self.map,
            0xfe00..=0xfff7 if self.map & 4 == 0 => 0xff, // no boot ROM
            0xfffa..=0xffff if self.map & 8 == 0 => 0xff,
            _ => self.ram[addr as usize],
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0xfc00..=0xfcff if self.map & 1 == 0 => self.suzy.write(addr as u8, value),
            0xfd91 if self.map & 2 == 0 => self.delay += self.suzy.paint(&mut self.ram),
            0xfd00..=0xfdff if self.map & 2 == 0 => self.mikey.write(addr as u8, value),
            0xfff9 => self.map = value,
            _ => self.ram[addr as usize] = value,
        }
    }
}

impl Machine for Lynx {
    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }

    fn pixels(&self) -> &[u16] {
        &self.pixels
    }

    fn audio(&self) -> &[i16] {
        &self.audio
    }

    fn fault(&self) -> Option<String> {
        self.suzy
            .exhausted
            .then(|| "Lynx sprite list exceeded the drawing budget".into())
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.suzy.set_pad(pads[0]);
        self.audio.clear();
        // One Mikey tick per microsecond. Carry fractional sample time and
        // the remainder of an instruction (or sprite DMA) across host frames.
        while self.audio.len() < 1600 {
            while self.delay < 4 {
                let cycles = self.step();
                self.delay += u32::from(cycles);
            }
            self.delay -= 4;
            self.suzy.tick();
            if let Some(y) = self.mikey.tick() {
                self.mikey.line(y, &self.ram, &mut self.pixels);
            }
            self.sample_phase += 48_000;
            if self.sample_phase >= 1_000_000 {
                self.sample_phase -= 1_000_000;
                self.audio.extend(self.mikey.sample());
            }
        }
        // A standalone program may just set the display base and draw to RAM
        // without programming the horizontal and vertical timer pair.
        if !self.mikey.scan_active() {
            for y in 0..HEIGHT {
                self.mikey.line(y, &self.ram, &mut self.pixels);
            }
        }
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(100_000);
        out.extend_from_slice(MAGIC);
        self.image_id.save(&mut out);
        self.save(&mut out);
        checksum(&out).save(&mut out);
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let bad = "invalid Lynx state";
        if !(24..=100_000).contains(&data.len()) || !data.starts_with(MAGIC) {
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
            return Err("Lynx state belongs to another program".into());
        }
        let mut restored = self.clone();
        restored.load(&mut input).map_err(|_| bad)?;
        if !input.is_empty()
            || restored.sample_phase >= 48_000
            || restored.delay > suzy::BUDGET + 8
            || !restored.suzy.valid()
        {
            return Err(bad.into());
        }
        restored.audio.clear();
        *self = restored;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
