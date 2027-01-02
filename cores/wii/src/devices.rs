//! The Wii keeps VI, PI and DSP registers on the 0x0c bus and maps
//! controller and AI registers through the Hollywood bus at 0x0d.

use crate::audio::Audio;
use crate::memory::MemoryError;
use crate::si::Serial;
use crate::video::Video;
use savestate::state;

#[derive(Default)]
pub struct Devices {
    pub vi: Video,
    pub si: Serial,
    pub audio: Audio,
    pi_mask: u32,
    pub clocks: u64,
}
state!(Devices {
    vi,
    si,
    audio,
    pi_mask,
    clocks
});

fn register(address: u32, size: usize) -> Result<(u32, u32, u32), MemoryError> {
    let bad = MemoryError::Unmapped { address, size };
    let reg = address & 0xfffc;
    match address >> 16 {
        0x0c00 | 0xcc00 if matches!(reg, 0x2000..=0x2074 | 0x3000 | 0x3004 | 0x5008 | 0x5030..=0x5038) => {}
        0x0d00 | 0xcd00 if matches!(reg, 0x10 | 0x6400..=0x643c | 0x6480..=0x64fc | 0x6c00..=0x6c0c) => {}
        _ => return Err(bad),
    }
    if !matches!(size, 1 | 2 | 4) {
        return Err(bad);
    }
    if address as usize & (size - 1) != 0 {
        return Err(MemoryError::Unaligned {
            address,
            alignment: size,
        });
    }
    let shift = (4 - (address & 3) - size as u32) * 8;
    let mask = (u32::MAX >> (32 - 8 * size)) << shift;
    Ok((reg, shift, mask))
}

impl Devices {
    // WPAR writes from the shared interpreter. No GX FIFO is attached.
    pub fn reset_gather_pipe(&mut self) {}

    fn cause(&self) -> u32 {
        (u32::from(self.vi.interrupt()) << 8)
            | self.audio.interrupts()
            | (u32::from(self.si.interrupt()) << 3)
    }

    pub fn interrupt(&self) -> bool {
        self.pi_mask & self.cause() != 0
    }

    fn word(&self, reg: u32, acknowledge: bool) -> u32 {
        match reg {
            0x10 => (self.clocks / 384) as u32,
            0x2000..=0x2074 => self.vi.read(reg as usize - 0x2000, self.clocks),
            0x3000 => self.cause() | (1 << 16),
            0x3004 => self.pi_mask,
            0x6400..=0x64fc => self.si.read(reg as usize - 0x6400, acknowledge),
            _ => self.audio.read(reg),
        }
    }

    pub fn read(&self, address: u32, size: usize) -> Result<u32, MemoryError> {
        let (reg, shift, mask) = register(address, size)?;
        Ok((self.word(reg, true) & mask) >> shift)
    }

    pub fn write(&mut self, address: u32, size: usize, bits: u32) -> Result<(), MemoryError> {
        let (reg, shift, mask) = register(address, size)?;
        let written = (bits << shift) & mask;
        let value = self.word(reg, false) & !mask | written;
        match reg {
            0x10 | 0x3000 => {}
            0x2000..=0x2074 => self.vi.write(reg as usize - 0x2000, value),
            0x3004 => self.pi_mask = value,
            0x6400..=0x64fc => self.si.write(reg as usize - 0x6400, value, written),
            _ => self.audio.write(reg, value, written),
        }
        Ok(())
    }
}
