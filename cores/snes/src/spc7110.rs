//! Epson SPC7110. Register and stream formats from fullsnes. For details
//! left open there, use the more recent ares model as measured through
//! https://github.com/gufranco/snes-spc7110-python (OPEN-QUESTIONS.md).
//! The optional Epson RTC has its own decoder on the cartridge.

use crate::cart::mirror;
use savestate::state;

const MIB: usize = 0x100000;
const MASK: u32 = 0x7fffff;

/// All three clients (CPU banks, stream decoder and data port) see the
/// same address lines. Expansion boards put a separate MiB at the end.
#[derive(Clone, Copy)]
struct Data<'a> {
    bytes: &'a [u8],
    mask: u32,
}

impl Data<'_> {
    fn read(self, addr: u32) -> u8 {
        if addr & 0x400000 != 0 && self.mask != MASK {
            return 0;
        }
        let offset = (addr & self.mask) as usize;
        let size = self.bytes.len();
        self.bytes[if offset < size {
            offset
        } else {
            mirror(offset, size)
        }]
    }
}

#[derive(Clone)]
pub(crate) struct Spc7110 {
    regs: [u8; 0x35],
    // The directory entry latches on a write to $4804, before the start.
    entry: [u8; 4],
    stream: Option<Stream>,
    now: u64,
    startup: u8,
    math_busy: u8,
    divide: bool,
}

state!(Spc7110 {
    regs,
    entry,
    stream,
    now,
    startup,
    math_busy,
    divide
});

impl Spc7110 {
    pub fn new() -> Self {
        let mut regs = [0; 0x35];
        regs[0x32] = 1;
        regs[0x33] = 2;
        Self {
            regs,
            entry: [0; 4],
            stream: None,
            now: 0,
            startup: 0,
            math_busy: 0,
            divide: false,
        }
    }

    pub fn valid_state(&self) -> bool {
        let r = &self.regs;
        self.startup <= 21
            && self.math_busy <= if self.divide { 41 } else { 31 }
            && r[3] < 128
            && r[8] == 0
            && r[11] < 4
            && r[12]
                == if self.stream.is_some() && self.startup == 0 {
                    0x80
                } else {
                    0
                }
            && r[0x13] < 128
            && r[0x18] < 128
            && r[0x1a] == 0
            && r[0x2e] <= 1
            && r[0x2f] & 0x7e == 0
            && (r[0x2f] & 0x80 != 0) == (self.math_busy != 0)
            && r[0x30] & 0x78 == 0
            && r[0x31..=0x34].iter().all(|&b| b <= 7)
            && self.stream.as_ref().is_none_or(Stream::valid)
    }

    pub fn sync(&mut self, clocks: u64) {
        let elapsed = clocks.saturating_sub(self.now).min(255) as u8;
        self.now = clocks;
        if self.startup != 0 {
            self.startup = self.startup.saturating_sub(elapsed);
            if self.startup == 0 && self.stream.is_some() {
                self.regs[12] = 0x80;
            }
        }
        if self.math_busy != 0 {
            self.math_busy = self.math_busy.saturating_sub(elapsed);
            if self.math_busy == 0 {
                self.calculate();
            }
        }
    }

    fn data<'a>(&self, rom: &'a [u8]) -> Data<'a> {
        let end = if rom.len() > 5 * MIB {
            rom.len() - MIB
        } else {
            rom.len()
        };
        Data {
            bytes: &rom[MIB..end],
            mask: (0x100000 << (self.regs[0x34] & 3)) - 1,
        }
    }

    fn register(addr: u32) -> Option<usize> {
        match addr {
            0x500000..=0x50ffff => Some(0),
            0x580000..=0x58ffff => Some(8),
            _ if addr & 0x40ffc0 == 0x004800 => Some((addr & 63) as usize),
            _ => None,
        }
    }

    fn memory(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        let offset = addr as usize & (MIB - 1);
        if addr & 0x400000 == 0 && addr & 0x8000 == 0 {
            if addr & 0x6000 == 0x6000 && !ram.is_empty() {
                return Some(if self.regs[0x30] & 0x80 != 0 {
                    ram[addr as usize & 0x1fff]
                } else {
                    0
                });
            }
            return None;
        }
        if (0x400000..0x800000).contains(&addr) {
            return (rom.len() > 5 * MIB && addr < 0x500000).then(|| rom[rom.len() - MIB + offset]);
        }
        let page = (addr >> 20) as usize & 3;
        if page == 0 || page == 1 && self.regs[0x34] & 4 != 0 {
            Some(rom[offset])
        } else {
            let bank = u32::from(self.regs[0x30 + page]);
            Some(self.data(rom).read(bank << 20 | offset as u32))
        }
    }

    /// Reading the live stream may decode a whole tile. Only do that on
    /// the copy when a debugger peeks at its next byte.
    pub fn read(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        match Self::register(addr) {
            Some(0) => Some(self.clone().decompressed(rom)),
            Some(i @ (1..=12 | 0x10..=0x18 | 0x1a | 0x20..=0x34)) => Some(self.regs[i]),
            Some(_) => None,
            None => self.memory(addr, rom, ram),
        }
    }

    pub fn read_cpu(&mut self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        match Self::register(addr) {
            Some(0) => {
                let left = self.word(9).wrapping_sub(1);
                self.regs[9..11].copy_from_slice(&left.to_le_bytes());
                Some(self.decompressed(rom))
            }
            Some(0x10) => {
                let value = self.regs[0x10];
                let mode = self.regs[0x18];
                let step = if mode & 1 == 0 {
                    1
                } else {
                    extend(self.word(0x16), mode & 4 != 0)
                };
                if mode & 16 != 0 {
                    let adjust = self.word(0x14).wrapping_add(step as u16);
                    self.regs[0x14..0x16].copy_from_slice(&adjust.to_le_bytes());
                } else {
                    self.bump(step);
                }
                self.fetch(rom);
                Some(value)
            }
            Some(0x1a) => {
                self.adjust(3, rom);
                Some(0)
            }
            _ => self.read(addr, rom, ram),
        }
    }

    pub fn write(&mut self, addr: u32, value: u8, rom: &[u8], ram: &mut [u8]) {
        let Some(i) = Self::register(addr) else {
            if addr & 0x40e000 == 0x6000 && self.regs[0x30] & 0x80 != 0 && !ram.is_empty() {
                ram[addr as usize & 0x1fff] = value;
            }
            return;
        };
        self.regs[i] = match i {
            1 | 2 | 4..=7 | 9 | 10 | 0x11 | 0x12 | 0x14..=0x17 | 0x20..=0x27 => value,
            3 | 0x13 | 0x18 => value & 0x7f,
            11 => value & 3,
            0x2e => value & 1,
            0x30 => value & 0x87,
            0x31..=0x34 => value & 7,
            _ => return,
        };
        match i {
            4 => {
                let base = self.pointer(1) + u32::from(value) * 4;
                self.entry = std::array::from_fn(|j| self.data(rom).read(base + j as u32));
            }
            6 => {
                let [mode, h, m, l] = self.entry;
                let seek = if self.regs[11] & 2 != 0 {
                    self.word(5)
                } else {
                    0
                };
                self.stream = (mode & 3 != 3)
                    .then(|| Stream::start(mode & 3, u32::from_be_bytes([0, h, m, l]), seek));
                self.regs[12] = 0;
                self.startup = 21;
            }
            0x13 | 0x18 => self.fetch(rom),
            0x14 => self.adjust(1, rom),
            0x15 => {
                self.adjust(2, rom);
                if self.regs[0x18] & 2 != 0 {
                    self.fetch(rom);
                }
            }
            0x25 | 0x27 => {
                self.divide = i == 0x27;
                self.math_busy = if self.divide { 41 } else { 31 };
                self.regs[0x2f] |= if self.divide { 0x80 } else { 0x81 };
            }
            _ => {}
        }
    }

    fn decompressed(&mut self, rom: &[u8]) -> u8 {
        let data = self.data(rom);
        let stride = if self.regs[11] & 1 != 0 {
            self.regs[7]
        } else {
            1
        };
        match &mut self.stream {
            Some(stream) if self.startup == 0 => stream.byte(data, stride),
            _ => 0,
        }
    }

    fn word(&self, at: usize) -> u16 {
        u16::from_le_bytes([self.regs[at], self.regs[at + 1]])
    }
    fn pointer(&self, at: usize) -> u32 {
        u32::from(self.word(at)) | u32::from(self.regs[at + 2]) << 16
    }
    fn adjustment(&self) -> u32 {
        extend(self.word(0x14), self.regs[0x18] & 8 != 0)
    }
    fn bump(&mut self, step: u32) {
        let address = self.pointer(0x11).wrapping_add(step) & MASK;
        self.regs[0x11..=0x13].copy_from_slice(&address.to_le_bytes()[..3]);
    }
    fn fetch(&mut self, rom: &[u8]) {
        let adjust = if self.regs[0x18] & 2 == 0 {
            0
        } else {
            self.adjustment()
        };
        let address = self.pointer(0x11).wrapping_add(adjust);
        self.regs[0x10] = self.data(rom).read(address);
    }
    fn adjust(&mut self, trigger: u8, rom: &[u8]) {
        if self.regs[0x18] >> 5 == trigger {
            self.bump(self.adjustment());
            self.fetch(rom);
        }
    }

    fn calculate(&mut self) {
        let signed = self.regs[0x2e] != 0;
        let result = if self.divide {
            let dividend = u32::from_le_bytes(self.regs[0x20..0x24].try_into().unwrap());
            let divisor = extend(self.word(0x26), signed);
            let (q, r) = if divisor == 0 {
                (0, dividend)
            } else if signed {
                let (a, b) = (dividend as i32, divisor as i32);
                (a.wrapping_div(b) as u32, a.wrapping_rem(b) as u32)
            } else {
                (dividend / divisor, dividend % divisor)
            };
            self.regs[0x2c..0x2e].copy_from_slice(&(r as u16).to_le_bytes());
            q
        } else {
            extend(self.word(0x20), signed).wrapping_mul(extend(self.word(0x24), signed))
        };
        self.regs[0x28..0x2c].copy_from_slice(&result.to_le_bytes());
        self.regs[0x2f] &= 0x7f;
    }
}

fn extend(value: u16, signed: bool) -> u32 {
    if signed {
        value as i16 as u32
    } else {
        u32::from(value)
    }
}

// The 53 probability states measured for this chip (fullsnes, SPC7110
// Decompression Algorithm). A likely bit usually advances one slot.
const PROB: [u8; 53] = [
    90, 37, 17, 8, 3, 1, 90, 63, 44, 32, 23, 17, 12, 9, 7, 5, 4, 3, 2, 90, 72, 58, 46, 38, 31, 25,
    21, 17, 14, 11, 9, 8, 7, 5, 4, 4, 3, 2, 2, 88, 77, 67, 59, 52, 46, 41, 37, 86, 79, 71, 65, 60,
    55,
];
const UNLIKELY: [u8; 53] = [
    1, 6, 8, 10, 12, 15, 7, 19, 21, 22, 23, 25, 26, 28, 29, 31, 32, 34, 35, 20, 39, 40, 42, 44, 45,
    46, 25, 26, 26, 27, 28, 29, 30, 31, 33, 33, 34, 35, 36, 39, 47, 48, 49, 50, 51, 44, 45, 47, 47,
    48, 49, 50, 51,
];

#[derive(Clone, Default)]
struct Stream {
    mode: u8,
    source: u32,
    seek: u16,
    next: [u8; 4],
    // Range is a count (128..256). Code is the point within the range.
    range: u16,
    code: u8,
    input: u8,
    bits: u8,
    // High bit holds the current most likely symbol.
    contexts: [u8; 32],
    history: u64,
    order: [u8; 16],
    tile: [u8; 32],
    cursor: u8,
}

state!(Stream {
    mode,
    source,
    seek,
    next,
    range,
    code,
    input,
    bits,
    contexts,
    history,
    order,
    tile,
    cursor
});

impl Stream {
    fn start(mode: u8, source: u32, seek: u16) -> Self {
        Self {
            mode,
            source: source & MASK,
            seek,
            order: std::array::from_fn(|i| i as u8),
            ..Self::default()
        }
    }

    fn valid(&self) -> bool {
        self.mode <= 2
            && self.cursor < 8 << self.mode
            && self.source <= MASK
            && (self.range == 0 && self.cursor == 0
                || self.seek == 0
                    && (128..=256).contains(&self.range)
                    && u16::from(self.code) < self.range)
            && self.bits < 8
            && self.contexts.iter().all(|c| c & 127 < 53)
            && self.order.iter().all(|&p| p < 16)
            && self.order.iter().fold(0u16, |set, &p| set | 1 << p) == 0xffff
    }

    fn fetch(&mut self, data: Data) -> u8 {
        let v = data.read(self.source);
        self.source = (self.source + 1) & MASK;
        v
    }

    fn bit(&mut self, data: Data, index: usize) -> usize {
        let state = self.contexts[index];
        let slot = (state & 127) as usize;
        let p = PROB[slot];
        let split = self.range - u16::from(p);
        let unlikely = u16::from(self.code) >= split;
        if unlikely {
            self.code -= split as u8;
            self.range = u16::from(p);
            let invert = (state ^ if p >= 0x50 { 0x80 } else { 0 }) & 0x80;
            self.contexts[index] = UNLIKELY[slot] | invert;
        } else {
            self.range = split;
            if split < 128 {
                let next = match slot {
                    5 | 18 | 38 => 5,
                    46 => 24,
                    52 => 43,
                    _ => slot as u8 + 1,
                };
                self.contexts[index] = (state & 128) | next;
            }
        }
        while self.range < 128 {
            if self.bits == 0 {
                self.input = self.fetch(data);
                self.bits = 8;
            }
            self.range *= 2;
            self.code = self.code << 1 | self.input >> 7;
            self.input <<= 1;
            self.bits -= 1;
        }
        usize::from(state >> 7) ^ usize::from(unlikely)
    }

    fn row(&mut self, data: Data) -> [u8; 4] {
        let mut planes = [0; 4];
        if self.mode == 0 {
            // A separate prediction tree for each nibble, then XOR
            // against the byte in the same position two rows ago.
            let mut value = 0;
            for base in [0, 15] {
                let mut node = 1;
                for _ in 0..4 {
                    node = node * 2 + self.bit(data, base + node - 1);
                }
                value = value << 4 | (node as u8 & 15);
            }
            planes[0] = value ^ (self.history >> 8) as u8;
            self.history = self.history << 8 | u64::from(planes[0]);
            return planes;
        }

        let depth = 1 << self.mode;
        let mask = (1 << depth) - 1;
        for _ in 0..8 {
            // The 2-bit predictor looks two pixels left. The 4-bit
            // predictor uses the previous pixel. Both also look up
            // one row, and diagonally up and left.
            let left = if self.mode == 1 {
                self.history >> 2
            } else {
                self.history
            };
            let a = (left & mask) as u8;
            let b = ((self.history >> (depth * 7)) & mask) as u8;
            let c = ((self.history >> (depth * 8)) & mask) as u8;
            let shape = match (a == b, b == c, a == c) {
                (true, true, _) => 0,
                (true, _, _) => 1,
                (_, true, _) => 2,
                (_, _, true) => 3,
                _ => 4,
            };
            let rank = if self.mode == 1 {
                let high = self.bit(data, shape);
                high * 2 + self.bit(data, 5 + shape * 2 + high)
            } else {
                let high = self.bit(data, 0);
                let pair = high * 2 + self.bit(data, 1 + high);
                let next = match pair {
                    0 => 3 + shape,
                    1 => 8 + shape,
                    _ => 11 + pair,
                };
                let base = match next {
                    3..=7 => 15 + (next - 3) * 2,
                    8..=12 => 25,
                    _ => 27 + (next - 13) * 2,
                };
                let bit = self.bit(data, next);
                pair * 4 + bit * 2 + self.bit(data, base + bit)
            };
            promote(&mut self.order, a);
            let mut ranked = self.order;
            for pixel in [c, b, a] {
                promote(&mut ranked, pixel);
            }
            let pixel = ranked[rank];
            self.history = self.history << depth | u64::from(pixel);
            for (i, plane) in planes[..depth].iter_mut().enumerate() {
                *plane = *plane << 1 | (pixel >> (depth - 1 - i) & 1);
            }
        }
        planes
    }

    fn byte(&mut self, data: Data, stride: u8) -> u8 {
        if self.cursor == 0 {
            if self.range == 0 {
                self.range = 256;
                self.code = self.fetch(data);
                for _ in 0..self.seek {
                    self.row(data);
                }
                self.seek = 0;
                self.next = self.row(data);
            }
            let depth = 1 << self.mode;
            // Each pair of bitplanes occupies 16 bytes, interleaved by
            // line. The stride counts rows, even in the middle of a tile.
            for y in 0..8 {
                for (i, &v) in self.next[..depth].iter().enumerate() {
                    let at = if depth == 1 {
                        y
                    } else {
                        (i / 2) * 16 + y * 2 + i % 2
                    };
                    self.tile[at] = v;
                }
                for _ in 0..stride {
                    self.next = self.row(data);
                }
            }
        }
        let result = self.tile[usize::from(self.cursor)];
        self.cursor = (self.cursor + 1) & ((8 << self.mode) - 1);
        result
    }
}

fn promote(order: &mut [u8; 16], pixel: u8) {
    let n = order.iter().position(|&p| p == pixel).unwrap();
    order[..=n].rotate_right(1);
}

#[cfg(test)]
#[path = "spc7110_tests.rs"]
mod tests;
