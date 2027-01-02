//! DSP audio DMA and AI sample counter. Transfers are in 32-byte blocks.
//! Each block supplies eight signed, big-endian stereo sample pairs.

use crate::memory::{Ram, main_range};
use savestate::state;

#[derive(Default)]
pub struct Audio {
    ai: [u32; 4],
    csr: u16,
    address: u32,
    control: u16,
    cursor: u32,
    left: u16,
    block: [u8; 32],
    index: u8,
    counter_phase: u8,
    dma_phase: u8,
}
state!(Audio {
    ai,
    csr,
    address,
    control,
    cursor,
    left,
    block,
    index,
    counter_phase,
    dma_phase
});

impl Audio {
    pub fn valid(&self) -> bool {
        self.index <= 8
            && self.counter_phase < 3
            && self.dma_phase < 3
            && self.address & !0x1fff_ffe0 == 0
            && self.cursor & !0x1fff_ffe0 == 0
            && self.left <= 0x7fff
    }

    pub fn interrupts(&self) -> u32 {
        (u32::from(self.ai[0] & 12 == 12) << 5) | (u32::from(self.csr & 24 == 24) << 6)
    }

    pub fn read(&self, reg: u32) -> u32 {
        match reg {
            0x5008 => self.csr as u32,
            0x5030 => self.address,
            0x5034 => self.control as u32,
            0x5038 => self.left.saturating_sub(1) as u32,
            _ => self.ai[(reg as usize - 0x6c00) / 4],
        }
    }

    fn reload(&mut self) {
        self.cursor = self.address;
        self.left = self.control & 0x7fff;
    }

    pub fn write(&mut self, reg: u32, value: u32, written: u32) {
        match reg {
            0x5008 => self.csr = (self.csr & 8 & !(written as u16)) | (value as u16 & 0x16),
            0x5030 => self.address = value & 0x1fff_ffe0,
            0x5034 => {
                let start = self.control & 0x8000 == 0 && value & 0x8000 != 0;
                self.control = value as u16;
                if start {
                    self.reload();
                    self.index = 8;
                    self.dma_phase = 0;
                } else if self.control & 0x8000 == 0 {
                    self.left = 0;
                }
            }
            0x5038 => {}
            0x6c00 => {
                self.ai[0] = (self.ai[0] & 8 & !written) | (value & 0x57);
                if written & 32 != 0 {
                    self.ai[2] = 0;
                    self.counter_phase = 0;
                }
            }
            _ => self.ai[(reg as usize - 0x6c00) / 4] = value,
        }
    }

    // One output sample at 48 kHz. Holding the previous value for one of
    // every three samples converts the low rate without changing pitch.
    pub fn sample(&mut self, ram: &Ram) -> [i16; 2] {
        if self.ai[0] & 1 != 0 {
            self.counter_phase += if self.ai[0] & 2 != 0 { 3 } else { 2 };
            if self.counter_phase >= 3 {
                self.counter_phase -= 3;
                self.ai[2] = self.ai[2].wrapping_add(1);
                if self.ai[2] == self.ai[3] && self.ai[0] & 16 == 0 {
                    self.ai[0] |= 8;
                }
            }
        }
        if self.control & 0x8000 == 0 || self.left == 0 {
            return [0; 2];
        }
        if self.index == 8 {
            self.index = 0;
            if let Some(r) = main_range(self.cursor, 32) {
                ram.read(r.start, &mut self.block);
            } else {
                self.block.fill(0);
            }
        }
        let at = usize::from(self.index) * 4;
        let sample = |i| i16::from_be_bytes([self.block[i], self.block[i + 1]]);
        let pair = [sample(at), sample(at + 2)];
        self.dma_phase += if self.ai[0] & 64 == 0 { 3 } else { 2 };
        if self.dma_phase >= 3 {
            self.dma_phase -= 3;
            self.index += 1;
            if self.index == 8 {
                self.cursor = (self.cursor + 32) & 0x1fff_ffe0;
                self.left -= 1;
                if self.left == 0 {
                    self.reload();
                    self.csr |= 8;
                }
            }
        }
        pair
    }
}
