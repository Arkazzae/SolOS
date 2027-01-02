//! 64 KiB sample RAM and OKI four-bit differential audio. Playback is
//! clocked in master ticks, independently of PSG and video sample rates.
use super::MASTER;
use savestate::state;

const END: u8 = 4;
const HALF: u8 = 8;
const PLAY: u8 = 0x20;
const STOP_AT_END: u8 = 0x40;

// floor(16 * 1.1^index) for the 49 OKI quantizer intervals.
const STEP: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190,
    209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552,
];

#[derive(Default, Clone)]
pub(super) struct Adpcm {
    ram: Vec<u8>,
    address: u16,
    reader: u16,
    writer: u16,
    length: u16,
    prefetched: u8,
    control: u8,
    rate: u8,
    flags: u8,
    playing: bool,
    low: bool,
    phase: u32,
    predictor: i32,
    index: i32,
}

state!(Adpcm {
    ram,
    address,
    reader,
    writer,
    length,
    prefetched,
    control,
    rate,
    flags,
    playing,
    low,
    phase,
    predictor,
    index
});

impl Adpcm {
    pub(super) fn new() -> Self {
        Self { ram: vec![0; 65536], ..Self::default() }
    }

    pub(super) fn validate(&self) -> bool {
        self.rate < 16
            && self.phase < self.interval()
            && (-2048..=2047).contains(&self.predictor)
            && (0..=48).contains(&self.index)
            && self.flags & !(END | HALF) == 0
            && (!self.playing || self.control & PLAY != 0)
    }

    fn interval(&self) -> u32 {
        MASTER * (16 - u32::from(self.rate))
    }

    pub(super) fn flags(&self) -> u8 {
        self.flags
    }

    pub(super) fn sample(&self) -> i32 {
        if self.playing { self.predictor * 6 } else { 0 }
    }

    fn decode(&mut self, nibble: u8) {
        let step = STEP[self.index as usize];
        let mut delta = step >> 3;
        for i in 0..3 {
            if nibble & (1 << i) != 0 {
                delta += step >> (2 - i);
            }
        }
        let signed = if nibble & 8 == 0 { delta } else { -delta };
        self.predictor = (self.predictor + signed).clamp(-2048, 2047);
        let change = [-1, -1, -1, -1, 2, 4, 6, 8][usize::from(nibble & 7)];
        self.index = (self.index + change).clamp(0, 48);
    }

    // Return the previous level only at a transition, so the PSG can
    // integrate that level up to the exact time this sample changed.
    pub(super) fn tick(&mut self, clocks: u32) -> Option<i32> {
        if !self.playing {
            return None;
        }
        self.phase += clocks * 32000;
        if self.phase < self.interval() {
            return None;
        }
        self.phase -= self.interval();
        let previous = self.sample();
        let data = self.ram[usize::from(self.reader)];
        self.decode(if self.low { data & 15 } else { data >> 4 });
        if self.low {
            self.consume();
        }
        self.low = !self.low;
        Some(previous)
    }

    fn consume(&mut self) {
        self.reader = self.reader.wrapping_add(1);
        if self.control & 0x10 == 0 {
            self.length = self.length.wrapping_sub(1);
            if self.length == 0 {
                self.flags = END;
                if self.control & STOP_AT_END != 0 {
                    self.playing = false;
                }
            } else if self.length < 0x8000 {
                self.flags |= HALF;
            }
        }
    }

    pub(super) fn push(&mut self, byte: u8) {
        self.ram[usize::from(self.writer)] = byte;
        self.writer = self.writer.wrapping_add(1);
        if self.control & 0x10 == 0 {
            self.length = self.length.saturating_add(1);
            self.flags &= !END;
            if self.length >= 0x8000 {
                self.flags &= !HALF;
            }
        }
    }

    pub(super) fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0x180a => {
                let previous = self.prefetched;
                self.prefetched = self.ram[usize::from(self.reader)];
                self.consume();
                previous
            }
            0x180c => (u8::from(self.playing) << 3) | u8::from(self.flags & END != 0),
            0x180d => self.control,
            0x180e => self.rate,
            _ => 0xff,
        }
    }

    pub(super) fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0x1808 => self.address = (self.address & 0xff00) | u16::from(value),
            0x1809 => self.address = (self.address & 0xff) | (u16::from(value) << 8),
            0x180a => self.push(value),
            0x180d if value & 0x80 != 0 => {
                *self = Self { ram: std::mem::take(&mut self.ram), ..Self::default() };
            }
            0x180d => {
                let rising = value & !self.control;
                self.control = value;
                if rising & 2 != 0 {
                    self.writer = self.address.wrapping_sub(u16::from(value & 1 == 0));
                }
                if rising & 8 != 0 {
                    self.reader = self.address.wrapping_sub(u16::from(value & 4 == 0));
                    self.low = false;
                }
                if value & 0x10 != 0 {
                    self.length = self.address;
                    self.flags = 0;
                }
                if rising & PLAY != 0 {
                    self.phase = 0;
                    self.playing = true;
                    self.flags &= !END;
                    self.index = 0;
                    self.predictor = 0;
                } else if value & PLAY == 0 {
                    self.playing = false;
                }
            }
            0x180e => {
                self.rate = value & 15;
                self.phase %= self.interval();
            }
            _ => {}
        }
    }
}
