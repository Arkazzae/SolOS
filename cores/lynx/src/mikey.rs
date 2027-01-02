//! Mikey's timers share a prescaler with the audio channels. A borrow from
//! one counter can serve as the next counter's clock.

use super::{HEIGHT, WIDTH};
use savestate::state;

#[derive(Clone)]
pub(super) struct Mikey {
    regs: [u8; 256],
    ticks: u8,
    audio_link: bool,
    irq: u8,
}

state!(Mikey {
    regs,
    ticks,
    audio_link,
    irq
});

impl Mikey {
    pub fn new() -> Self {
        Self {
            regs: [0; 256],
            ticks: 0,
            audio_link: false,
            irq: 0,
        }
    }

    pub fn read(&self, port: u8) -> u8 {
        match port {
            0x80 | 0x81 => self.irq,
            0x88 => 1,
            0x8b => (self.regs[0x8b] & self.regs[0x8a]) | (0x15 & !self.regs[0x8a]),
            0x8c => 0xa0, // empty UART, no link
            _ => self.regs[port as usize],
        }
    }

    pub fn write(&mut self, port: u8, value: u8) {
        let i = usize::from(port);
        match port {
            0x80 => self.irq &= !value,
            0x81 => self.irq |= value,
            0x00..=0x1f if i % 4 == 1 => self.control(i, value),
            0x20..=0x3f if i % 8 == 5 => self.control(i, value),
            0xa0..=0xaf => self.regs[i] = value & 15,
            _ => self.regs[i] = value,
        }
    }

    fn control(&mut self, i: usize, value: u8) {
        self.regs[i] = value & !0x40;
        if value & 0x40 != 0 {
            self.regs[i + 2] &= !8;
        }
    }

    pub fn irq(&self) -> bool {
        self.irq != 0
    }

    // The four-register groups start with backup, control, count and status.
    // The top nibble of an audio timer's status holds shifter bits 8..11.
    fn timer(&mut self, i: usize, link: bool) -> bool {
        let r = &mut self.regs;
        let ctl = r[i + 1];
        if ctl & 8 == 0 || (ctl & 16 == 0 && r[i + 3] & 8 != 0) {
            return false;
        }
        let source = ctl & 7;
        let clock = if source == 7 {
            link
        } else {
            self.ticks & ((1 << source) - 1) == 0
        };
        r[i + 3] &= !7;
        if !clock {
            return false;
        }
        r[i + 3] |= 6;
        if r[i + 2] != 0 {
            r[i + 2] -= 1;
            return false;
        }
        r[i + 3] |= 9;
        if ctl & 16 != 0 {
            r[i + 2] = r[i];
        }
        if i < 32 && i != 16 && ctl & 0x80 != 0 {
            self.irq |= 1 << (i / 4);
        }
        true
    }

    pub fn scan_active(&self) -> bool {
        self.regs[1] & 8 != 0 && self.regs[9] & 15 == 15
    }

    /// Advance the 1 MHz clock, returning the visible scanline, if any.
    pub fn tick(&mut self) -> Option<usize> {
        self.ticks = self.ticks.wrapping_add(1);
        let horizontal = self.timer(0, false);
        let v = usize::from(self.regs[10]);
        let vertical = self.timer(8, horizontal);
        self.timer(16, vertical);
        self.timer(24, false);

        let mut link = self.audio_link;
        for i in [4, 12, 20, 28] {
            link = self.timer(i, link);
        }
        for i in [0x20, 0x28, 0x30, 0x38] {
            link = self.timer(i + 4, link);
            if link {
                self.shift(i);
            }
        }
        self.audio_link = link;

        if horizontal && self.scan_active() && v < HEIGHT {
            Some(HEIGHT - 1 - v)
        } else {
            None
        }
    }

    fn shift(&mut self, i: usize) {
        let r = &mut self.regs;
        let feedback = u16::from(r[i + 1]);
        let taps = (feedback & 63) | ((feedback & 0xc0) << 4) | u16::from(r[i + 5] & 0x80);
        let old = u16::from(r[i + 3]) | (u16::from(r[i + 7] & 0xf0) << 4);
        let positive = (old & taps).count_ones() & 1 == 0;
        let next = (old << 1) | u16::from(positive);
        r[i + 3] = next as u8;
        r[i + 7] = (r[i + 7] & 15) | ((next >> 4) as u8 & 0xf0);

        let volume = i16::from(r[i] as i8);
        let level = if positive { volume } else { -volume };
        let out = if r[i + 5] & 0x20 == 0 {
            level
        } else {
            i16::from(r[i + 2] as i8) + level
        };
        r[i + 2] = out.clamp(-128, 127) as u8;
    }

    /// AUDxOUT can be written directly, even with its counter stopped.
    pub fn sample(&self) -> [i16; 2] {
        let mut sample = [0; 2];
        for channel in 0..4 {
            let output = i16::from(self.regs[0x22 + 8 * channel] as i8);
            for (ear, shift) in sample.iter_mut().zip([4, 0]) {
                let route = 1 << (channel + shift);
                if self.regs[0x50] & route != 0 {
                    continue;
                }
                let volume = if self.regs[0x44] & route != 0 {
                    (self.regs[0x40 + channel] >> shift) & 15
                } else {
                    16
                };
                *ear += output * i16::from(volume) * 4;
            }
        }
        sample
    }

    pub fn line(&self, y: usize, ram: &[u8], pixels: &mut [u16]) {
        let row = &mut pixels[y * WIDTH..(y + 1) * WIDTH];
        if self.regs[0x92] & 1 == 0 {
            row.fill(0);
            return;
        }
        let palette: [u16; 16] = std::array::from_fn(|pen| {
            let green = u16::from(self.regs[0xa0 + pen] & 15);
            let br = u16::from(self.regs[0xb0 + pen]);
            let (blue, red) = (br >> 4, br & 15);
            let to5 = |n: u16| n << 1 | n >> 3;
            (to5(red) << 11) | (((green * 4) | (green >> 2)) << 5) | to5(blue)
        });
        let base = u16::from_le_bytes([self.regs[0x94], self.regs[0x95]]);
        let flip = self.regs[0x92] & 2 != 0;
        for (x, pair) in row.chunks_exact_mut(2).enumerate() {
            let offset = (y * (WIDTH / 2) + x) as u16;
            let (address, shift) = if flip {
                ((base | 3).wrapping_sub(offset), 0)
            } else {
                ((base & !3).wrapping_add(offset), 4)
            };
            let byte = usize::from(ram[address as usize]);
            pair[0] = palette[(byte >> shift) & 15];
            pair[1] = palette[(byte >> (4 - shift)) & 15];
        }
    }
}
