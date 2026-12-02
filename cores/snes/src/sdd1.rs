//! S-DD1 ROM banking and streaming entropy decoder. The stream starts in
//! the low nibble of its header. Code groups share Golomb runs; probability
//! contexts adapt independently. No decompressed graphics packs are used.
//! Hardware format: https://problemkaputt.de/fullsnes.htm#snescartsdd1decompressionalgorithm
use crate::cart::mirror;
use savestate::state;

// Documented chip state table (Fullsnes / Andreas Naive's S-DD1 research).
const CODE_SIZE: [u8; 33] = [
    0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 0, 1, 2, 3, 4, 5, 6,
    7,
];
const ENTRY_LPS: [u8; 8] = [1, 2, 4, 8, 12, 16, 18, 22];

#[derive(Clone, Default)]
struct Decoder {
    cursor: u32,
    input: u8,
    bits: u8,
    layout: u8,
    context_mode: u8,
    runs: [u8; 8],
    tails: [bool; 8],
    states: [u8; 32],
    mps: [bool; 32],
    history: [u16; 8],
    pair: u8,
    row: u8,
    second: bool,
    pending: u8,
}
state!(Decoder {
    cursor,
    input,
    bits,
    layout,
    context_mode,
    runs,
    tails,
    states,
    mps,
    history,
    pair,
    row,
    second,
    pending
});

impl Decoder {
    fn new(address: u32, read: &mut impl FnMut(u32) -> u8) -> Self {
        let header = read(address);
        Self {
            cursor: (address + 1) & 0xffffff,
            input: header << 4,
            bits: 4,
            layout: header >> 6,
            context_mode: (header >> 4) & 3,
            ..Self::default()
        }
    }

    fn valid(&self) -> bool {
        self.cursor < 0x1000000
            && self.bits <= 8
            && self.layout < 4
            && self.context_mode < 4
            && self.states.iter().all(|&s| s < 33)
            && self.runs.iter().all(|&n| n <= 128)
            && self.pair < 8
            && self.pair & 1 == 0
            && self.row < 8
    }

    fn input_bit(&mut self, read: &mut impl FnMut(u32) -> u8) -> u8 {
        if self.bits == 0 {
            self.input = read(self.cursor);
            self.cursor = (self.cursor + 1) & 0xffffff;
            self.bits = 8;
        }
        let bit = self.input >> 7;
        self.input <<= 1;
        self.bits -= 1;
        bit
    }

    fn pixel_bit(&mut self, plane: usize, read: &mut impl FnMut(u32) -> u8) -> u8 {
        let history = self.history[plane];
        let (high, low) =
            [(0x1c0, 1), (0x180, 1), (0xc0, 1), (0x180, 3)][usize::from(self.context_mode)];
        let context = ((plane & 1) << 4) | usize::from(((history & high) >> 5) | (history & low));
        let state = self.states[context];
        let group = usize::from(CODE_SIZE[usize::from(state)]);
        if self.runs[group] == 0 && !self.tails[group] {
            let tail = self.input_bit(read) != 0;
            self.tails[group] = tail;
            if tail {
                // The suffix is bit-reversed and complemented: each next
                // stream bit selects a successively larger run-length bit.
                let mut run = 0;
                for n in 0..group {
                    run |= (self.input_bit(read) ^ 1) << n;
                }
                self.runs[group] = run;
            } else {
                self.runs[group] = 1 << group;
            }
        }
        let lps = self.runs[group] == 0;
        if lps {
            self.tails[group] = false;
        } else {
            self.runs[group] -= 1;
        }
        let bit = u8::from(self.mps[context] ^ lps);
        if self.runs[group] == 0 && !self.tails[group] {
            self.states[context] = if lps {
                if state < 2 {
                    self.mps[context] = !self.mps[context];
                }
                match state {
                    0 => 25,
                    1 => 1,
                    2..=24 => state - 1,
                    _ => ENTRY_LPS[usize::from(state - 25)],
                }
            } else if state == 0 {
                25
            } else if matches!(state, 24 | 32) {
                24
            } else {
                state + 1
            };
        }
        self.history[plane] = history.wrapping_shl(1) | u16::from(bit);
        bit
    }

    fn next(&mut self, read: &mut impl FnMut(u32) -> u8) -> u8 {
        if self.layout == 3 {
            let mut byte = 0;
            for plane in 0..8 {
                byte |= self.pixel_bit(plane, read) << plane;
            }
            return byte;
        }
        if self.second {
            self.second = false;
            self.row = (self.row + 1) & 7;
            if self.row == 0 {
                let planes = [2, 8, 4][usize::from(self.layout)];
                self.pair = (self.pair + 2) & (planes - 1);
            }
            return self.pending;
        }
        let plane = usize::from(self.pair);
        let mut a = 0;
        let mut b = 0;
        for _ in 0..8 {
            a = (a << 1) | self.pixel_bit(plane, read);
            b = (b << 1) | self.pixel_bit(plane + 1, read);
        }
        self.pending = b;
        self.second = true;
        a
    }
}

#[derive(Clone)]
pub(crate) struct Sdd1 {
    enable: u8,
    request: u8,
    banks: [u8; 4],
    sources: [u32; 8],
    sizes: [u16; 8],
    active: bool,
    decoder: Decoder,
}
state!(Sdd1 {
    enable,
    request,
    banks,
    sources,
    sizes,
    active,
    decoder
});

impl Sdd1 {
    pub fn new() -> Self {
        Self {
            enable: 0,
            request: 0,
            banks: [0, 1, 2, 3],
            sources: [0; 8],
            sizes: [0; 8],
            active: false,
            decoder: Decoder::default(),
        }
    }

    pub fn valid(&self) -> bool {
        self.banks.iter().all(|b| b & !0x8f == 0)
            && self.sources.iter().all(|&a| a < 0x1000000)
            && self.decoder.valid()
    }

    pub fn read_register(&self, reg: u16, rom: &[u8]) -> u8 {
        match reg & 15 {
            0 => self.enable,
            1 => self.request,
            n @ 4..=7 => self.banks[usize::from(n - 4)],
            _ => rom[mirror(usize::from(0x4800 | (reg & 15)), rom.len())],
        }
    }

    pub fn write_register(&mut self, reg: u16, value: u8) {
        match reg & 15 {
            0 => self.enable = value,
            1 => self.request = value,
            n @ 4..=7 => self.banks[usize::from(n - 4)] = value & 0x8f,
            _ => {}
        }
    }

    pub fn observe_dma_write(&mut self, reg: u16, value: u8) {
        let channel = usize::from((reg >> 4) & 7);
        match reg & 15 {
            n @ 2..=4 => {
                let shift = (n - 2) * 8;
                self.sources[channel] =
                    (self.sources[channel] & !(0xff << shift)) | u32::from(value) << shift;
            }
            5 => self.sizes[channel] = (self.sizes[channel] & 0xff00) | u16::from(value),
            6 => self.sizes[channel] = (self.sizes[channel] & 0xff) | u16::from(value) << 8,
            _ => {}
        }
    }

    pub fn rom_index(&self, address: u32) -> Option<usize> {
        if address & 0xc00000 == 0xc00000 {
            return Some(
                (usize::from(self.banks[(address as usize >> 20) & 3] & 15) << 20)
                    | (address as usize & 0xfffff),
            );
        }
        if address & 0x408000 != 0x008000 {
            return None;
        }
        let mut bank = address as usize >> 16 & 0x3f;
        let select = if address & 0x800000 == 0 { 1 } else { 3 };
        if bank & 0x20 != 0 && self.banks[select] & 0x80 != 0 {
            bank &= !0x20;
        }
        Some((bank * 0x8000) | (address as usize & 0x7fff))
    }

    /// The ROM banks at $C0-$FF, and the LoROM banks' switches.
    pub fn banks(&self) -> [u8; 4] {
        self.banks
    }

    /// A DMA channel is set to read decompressed data from $C0-$FF.
    pub fn decompressing(&self) -> bool {
        self.enable & self.request != 0
    }

    pub fn read_stream(&mut self, address: u32, rom: &[u8]) -> u8 {
        let banks = self.banks;
        let mut read = |addr: u32| {
            let bank = usize::from(banks[(addr as usize >> 20) & 3] & 15);
            rom[mirror((bank * 0x100000) | (addr as usize & 0xfffff), rom.len())]
        };
        let enabled = self.enable & self.request;
        if enabled == 0 {
            return read(address);
        }
        for channel in 0..8 {
            let bit = 1 << channel;
            if enabled & bit != 0 && address == self.sources[channel] {
                if !self.active {
                    self.decoder = Decoder::new(address, &mut read);
                    self.active = true;
                }
                let value = self.decoder.next(&mut read);
                self.sizes[channel] = self.sizes[channel].wrapping_sub(1);
                if self.sizes[channel] == 0 {
                    self.request &= !bit;
                    self.active = false;
                }
                return value;
            }
        }
        read(address)
    }
}

#[cfg(test)]
#[path = "sdd1_tests.rs"]
mod tests;
