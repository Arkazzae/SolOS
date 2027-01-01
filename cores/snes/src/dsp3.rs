//! DSP-3 commands used by SD Gundam GX. See Overload's DSP-3 description
//! (https://www.crazysmart.net.au/dsp/dsp3.html), in particular the bit
//! stream format, and the accompanying dsp3-intro bus capture for the boot
//! diagnostics, the 02h exchange and the order and costs of 1Eh cells.
//! The chip is always ready here. DR transfers are words, low byte first,
//! except for commands, directions and individual terrain and cost bytes.

use savestate::state;

const RQM: u8 = 0x80;
const USF1: u8 = 0x40; // 38h needs more bits, or 1Eh wants the result range
const DRS: u8 = 0x10;
const DRC: u8 = 0x04;

#[derive(Clone)]
pub(crate) struct Dsp3 {
    command: u8, // 0 while idle
    step: usize,
    dr: u16,
    high: bool,
    x: u16,
    y: u16,
    remaining: u16,
    planes: [u8; 8],
    board: Board,
    decoder: Decoder,
}

state!(Dsp3 { command, step, dr, high, x, y, remaining, planes, board, decoder });

impl Dsp3 {
    pub fn new() -> Self {
        Self {
            dr: 0x80,
            board: Board { cost: vec![255; SQUARE], distance: vec![255; SQUARE], ..Board::default() },
            decoder: Decoder { symbols: vec![0; 512], ..Decoder::default() },
            command: 0,
            step: 0,
            high: false,
            x: 0,
            y: 0,
            remaining: 0,
            planes: [0; 8],
        }
    }

    pub fn valid_state(&self) -> bool {
        if self.high && self.byte_mode() || !self.board.valid_state() || !self.decoder.valid_state() {
            return false;
        }
        match self.command {
            0 => self.step == 0 && self.dr == 0x80,
            0x02 => self.step <= 7,
            0x03 | 0x0f | 0x2f | 0x3e => self.step <= 1,
            0x06 => self.step == 0,
            0x07 => self.step <= 3,
            0x18 => self.step == 0 || self.step <= 8 && self.remaining > 0,
            0x1e => match self.step {
                0 | 4 | 5 | 8 => true,
                1..=3 | 6 | 7 => self.board.active(),
                _ => false,
            },
            0x1f => self.step <= 1024,
            0x38 => match self.step {
                0 => true,
                1 => (1..=512).contains(&self.decoder.size),
                2 => self.decoder.size > 0 && self.decoder.remaining > 0 && self.decoder.available < 25,
                3 => self.decoder.width != 0,
                _ => false,
            },
            _ => false,
        }
    }

    fn byte_mode(&self) -> bool {
        matches!((self.command, self.step), (0, _) | (0x07, 0) | (0x1e, 2 | 3 | 7))
    }

    pub fn read_status(&self) -> u8 {
        let request = matches!((self.command, self.step), (0x38, 2) | (0x1e, 5));
        RQM | if request { USF1 } else { 0 }
            | if self.byte_mode() { DRC } else if self.high { DRS } else { 0 }
    }

    pub fn peek_data(&self) -> u8 {
        self.dr.to_le_bytes()[self.high as usize]
    }

    pub fn read_data(&mut self) -> u8 {
        let value = self.peek_data();
        self.transfer();
        value
    }

    pub fn write_data(&mut self, value: u8) {
        let mut bytes = self.dr.to_le_bytes();
        bytes[self.high as usize] = value;
        self.dr = u16::from_le_bytes(bytes);
        self.transfer();
    }

    fn idle(&mut self) {
        self.command = 0;
        self.step = 0;
        self.dr = 0x80;
    }

    /// Reading and writing both advance the same handshake. Each step
    /// describes the transfer which just finished.
    fn transfer(&mut self) {
        if !self.high && !self.byte_mode() {
            self.high = true;
            return;
        }
        self.high = false;
        let word = self.dr;
        let step = self.step;
        self.step += 1;
        match (self.command, step) {
            (0, _) => {
                self.step = 0;
                match word as u8 {
                    cmd @ (0x02 | 0x03 | 0x06 | 0x07 | 0x0f | 0x18 | 0x1e | 0x1f | 0x2f | 0x38 | 0x3e) => {
                        self.command = cmd;
                    }
                    _ => self.idle(),
                }
            }

            // 02h: one setup word, then (id, flags, x, y) records.
            // Only zero flags and the FFFFh end marker seen so far.
            (0x02, 0 | 1) => {}
            (0x02, 2) if word == 0xffff => self.idle(),
            (0x02, 2) => {}
            (0x02, 3) => self.x = word,
            (0x02, 4) => {
                self.y = word;
                self.dr = 1;
            }
            (0x02, 5) => self.dr = self.x,
            (0x02, 6) => self.dr = self.y,
            (0x02, 7) => self.step = 1,

            (0x06, 0) => {
                [self.board.width, self.board.height] = word.to_le_bytes();
                self.idle();
            }
            (0x03, 0) | (0x3e, 0) => {
                if self.command == 0x3e {
                    self.board.start(word);
                }
                self.dr = self.board.offset(word);
            }
            (0x07, 0) => self.x = word & 0xff,
            (0x07, 1) => {
                let [x, y] = word.to_le_bytes();
                let (dx, dy) = direction(self.x);
                self.dr = self.board.translate(x, y, dx, dy);
            }
            (0x07, 2) => self.dr = self.board.offset(word),

            (0x0f, 0) => self.dr = 0,
            (0x2f, 0) => self.dr = 0x0300,
            (0x1f, 0..=1023) => self.dr = diagnostic(step as u16),

            // Transpose eight 8-bit pixels into eight bit planes.
            (0x18, 0) if word != 0 => self.remaining = word,
            (0x18, 1..=4) => {
                for pixel in word.to_le_bytes() {
                    for (n, plane) in self.planes.iter_mut().enumerate() {
                        *plane = (*plane << 1) | (pixel >> n & 1);
                    }
                }
                if step == 4 {
                    self.dr = u16::from_le_bytes([self.planes[0], self.planes[1]]);
                }
            }
            (0x18, 5..=7) => {
                let i = (step - 4) * 2;
                self.dr = u16::from_le_bytes([self.planes[i], self.planes[i + 1]]);
            }
            (0x18, 8) if self.remaining > 1 => {
                self.remaining -= 1;
                self.step = 1;
            }

            // 1Eh interleaves word cell numbers and single-byte transfers.
            // Each list ends in FFFFh. The second range can be smaller.
            (0x1e, 0 | 5) => {
                self.board.range(word, step == 5);
                self.next_cell(step == 5);
            }
            (0x1e, 1 | 6) => {
                if step == 6 {
                    self.dr = u16::from(self.board.distance[self.board.index()]);
                }
            }
            (0x1e, 2) => self.x = word & 0xff,
            (0x1e, 3 | 7) => {
                if step == 3 {
                    self.board.enter(self.x as u8, word as u8);
                }
                self.board.advance();
                self.next_cell(step == 7);
            }
            (0x1e, 4) => self.board.search(),

            (0x38, 0) if (1..=512).contains(&word) => self.decoder.reset(word),
            (0x38, 1) if word != 0 => self.decoder.remaining = word,
            (0x38, 2 | 3) => {
                if step == 2 {
                    self.decoder.append(word);
                }
                if self.decoder.remaining == 0 {
                    self.idle();
                } else if let Some(result) = self.decoder.next() {
                    self.dr = result;
                    self.step = 3;
                } else {
                    self.step = 2;
                }
            }
            _ => self.idle(),
        }
    }

    fn next_cell(&mut self, output: bool) {
        if self.board.active() {
            self.dr = self.board.cell();
            self.step = if output { 6 } else { 1 };
        } else {
            self.dr = 0xffff;
            self.step = if output { 8 } else { 4 };
        }
    }
}

/// 38h, a Shannon-Fano code with a transmitted alphabet. Bits arrive
/// MSB first in each little-endian word. Leave a field in the reservoir
/// until all its bits are here, even across a save and reload.
#[derive(Clone, Default)]
struct Decoder {
    bits: u64,
    available: u8,
    size: u16,
    filled: u16,
    symbols: Vec<u16>,
    remaining: u16,
    width: u8,
    widths: [u8; 8],
    bases: [u16; 8],
    offset: bool,
}

state!(Decoder { bits, available, size, filled, symbols, remaining, width, widths, bases, offset });

impl Decoder {
    fn reset(&mut self, size: u16) {
        self.bits = 0;
        self.available = 0;
        self.size = size;
        self.filled = 0;
        self.width = 0;
        self.offset = false;
    }

    fn valid_state(&self) -> bool {
        if self.symbols.len() != 512 || self.size > 512 || self.filled > self.size
            || self.available > 40 || self.bits >> self.available != 0
            || self.symbols[..usize::from(self.filled)].iter().any(|&v| v > 511)
        {
            return false;
        }
        if self.width == 0 {
            return !self.offset;
        }
        if !matches!(self.width, 2 | 3) || self.filled != self.size || self.size == 0 {
            return false;
        }
        let mut base = 0;
        for i in 0..1 << self.width {
            if !(1..=8).contains(&self.widths[i]) || self.bases[i] != base {
                return false;
            }
            base += 1 << self.widths[i];
        }
        true
    }

    fn append(&mut self, word: u16) {
        self.bits = self.bits << 16 | u64::from(word);
        self.available += 16;
    }

    fn peek(&self, n: u8) -> Option<u16> {
        Some((self.bits >> self.available.checked_sub(n)?) as u16)
    }

    fn take(&mut self, n: u8) -> Option<u16> {
        let result = self.peek(n)?;
        self.available -= n;
        self.bits &= (1 << self.available) - 1;
        Some(result)
    }

    fn next(&mut self) -> Option<u16> {
        while self.filled < self.size {
            let code = self.peek(2)?;
            let n = [9, 0, 1, 4][usize::from(code)];
            let value = self.take(2 + n)? & ((1 << n) - 1);
            let i = usize::from(self.filled);
            let previous = if i == 0 { 0 } else { self.symbols[i - 1] };
            self.symbols[i] = if code == 0 {
                value
            } else {
                (previous + (1 << (code - 1)) + value) & 511
            };
            self.filled += 1;
        }
        if self.width == 0 {
            let width = 2 + self.peek(1)? as u8;
            let groups = 1 << width;
            if usize::from(self.available) < 1 + groups * 3 {
                return None;
            }
            self.take(1)?;
            let mut base = 0;
            for i in 0..groups {
                let width = self.take(3)? as u8 + 1;
                self.widths[i] = width;
                self.bases[i] = base;
                base += 1 << width;
            }
            self.width = width;
        }

        // A run has two output words: its flagged length followed by
        // the 8- or 12-bit offset. Together they count as one symbol.
        if self.offset {
            let n = if self.peek(1)? == 0 { 8 } else { 12 };
            let value = self.take(n + 1)? & ((1 << n) - 1);
            self.offset = false;
            self.remaining -= 1;
            return Some(value);
        }
        let group = usize::from(self.peek(self.width)?);
        let width = self.widths[group];
        let tail = self.take(self.width + width)? & ((1 << width) - 1);
        let index = usize::from(self.bases[group]) + usize::from(tail);
        let symbol = if index < usize::from(self.size) { self.symbols[index] } else { 0 };
        if symbol & 256 == 0 {
            self.remaining -= 1;
            Some(symbol)
        } else {
            self.offset = true;
            Some(0x8000 | ((symbol & 255) + 2))
        }
    }
}

// Axial hex coordinates, starting north and going clockwise. On the
// cartridge's map every odd column is drawn half a cell lower.
const HEX: [(i16, i16); 6] = [(0, -1), (1, -1), (1, 0), (0, 1), (-1, 1), (-1, 0)];

fn direction(n: u16) -> (i16, i16) {
    if n < 12 { HEX[usize::from(n % 6)] } else { (0, 0) }
}

// Each of the six sectors holds triangular rows of 1..18 cells (1Fh).
// Keep the cost fields in a square centred at the origin so each of a
// cell's neighbours is a constant displacement away.
const RADIUS: i16 = 18;
const SIDE: i16 = RADIUS * 2 + 1;
const CENTRE: i16 = RADIUS * (SIDE + 1);
const SQUARE: usize = (SIDE * SIDE) as usize;

#[derive(Clone, Default)]
struct Board {
    width: u8,
    height: u8,
    origin: u16,
    loaded: i16,
    returned: i16,
    first: i16,
    last: i16,
    sector: i16,
    radius: i16,
    position: i16,
    cost: Vec<u8>,
    distance: Vec<u8>,
}

state!(Board { width, height, origin, loaded, returned, first, last, sector, radius, position, cost, distance });

/// One side of a ring, in the same orientation as the on-wire order.
fn coordinates(sector: i16, radius: i16, position: i16) -> (i16, i16) {
    let (a, b) = HEX[sector as usize];
    let (u, v) = HEX[((sector + 2) % 6) as usize];
    (a * radius + u * position, b * radius + v * position)
}

fn index((x, y): (i16, i16)) -> usize {
    (CENTRE + x + SIDE * y) as usize
}

impl Board {
    fn valid_state(&self) -> bool {
        self.cost.len() == SQUARE && self.distance.len() == SQUARE
            && (0..=RADIUS).contains(&self.loaded) && (0..=RADIUS).contains(&self.returned)
            && (0..=RADIUS).contains(&self.last) && (0..=255).contains(&self.first)
            && (0..=6).contains(&self.sector) && (0..=255).contains(&self.radius)
            && (0..self.radius.max(1)).contains(&self.position)
    }

    fn offset(&self, cell: u16) -> u16 {
        let [x, y] = cell.to_le_bytes();
        let n = u16::from(y) * u16::from(self.width) + u16::from(x);
        // The intermediate doubled offset is signed 16-bit.
        ((n << 1) as i16 >> 1) as u16
    }

    fn translate(&self, x: u8, y: u8, dx: i16, dy: i16) -> u16 {
        let wrap = |v: i16, n: u8| v.rem_euclid(i16::from(n).max(1)) as u8;
        let row = i16::from(y) + dy + ((dx + i16::from(x & 1)) >> 1);
        u16::from_le_bytes([wrap(i16::from(x) + dx, self.width), wrap(row, self.height)])
    }

    fn start(&mut self, origin: u16) {
        self.origin = origin;
        self.loaded = 0;
        self.returned = 0;
        self.cost.fill(255);
        self.distance.fill(255);
        self.distance[CENTRE as usize] = 0;
    }

    fn range(&mut self, word: u16, output: bool) {
        let [low, high] = word.to_le_bytes();
        let done = if output { &mut self.returned } else { &mut self.loaded };
        self.first = i16::from(low).max(*done + 1);
        self.last = i16::from(high).min(RADIUS);
        *done = (*done).max(self.last);
        self.sector = 0;
        self.radius = self.first;
        self.position = 0;
    }

    fn active(&self) -> bool {
        self.sector < 6 && self.first >= 1 && self.first <= self.radius && self.radius <= self.last
    }

    fn advance(&mut self) {
        self.position += 1;
        if self.position == self.radius {
            self.position = 0;
            self.radius += 1;
            if self.radius > self.last {
                self.sector += 1;
                self.radius = self.first;
            }
        }
    }

    fn cell(&self) -> u16 {
        let (dx, dy) = coordinates(self.sector, self.radius, self.position);
        let [x, y] = self.origin.to_le_bytes();
        self.offset(self.translate(x, y, dx, dy))
    }

    fn index(&self) -> usize {
        index(coordinates(self.sector, self.radius, self.position))
    }

    fn enter(&mut self, terrain: u8, cost: u8) {
        let i = self.index();
        self.cost[i] = if terrain < 0x40 { cost } else { 255 };
        self.distance[i] = if self.radius == 1 && terrain & 1 == 0 && cost <= 30 { cost } else { 255 };
    }

    /// The measured costs are order dependent. Sweep each inner ring
    /// counterclockwise, taking a cheaper route in from any neighbour
    /// before offering a route out to all six. Distances over 30 read FFh.
    fn search(&mut self) {
        let delta = HEX.map(|(x, y)| x + y * SIDE);
        for r in 1..self.loaded {
            for sector in (0..6).rev() {
                for pos in (0..r).rev() {
                    let i = index(coordinates(sector, r, pos));
                    if self.cost[i] > 30 {
                        continue;
                    }
                    let neighbours = delta.map(|d| (i as i16 + d) as usize);
                    let best = neighbours.iter().map(|&j| self.distance[j]).min().unwrap();
                    self.relax(i, best);
                    for j in neighbours {
                        self.relax(j, self.distance[i]);
                    }
                }
            }
        }
    }

    fn relax(&mut self, i: usize, from: u8) {
        let total = from.saturating_add(self.cost[i]);
        if total <= 30 {
            self.distance[i] = self.distance[i].min(total);
        }
    }
}

/// 1Fh self-test. Recover the regular tables from their geometry, including
/// the two triangular layouts used for path finding. No firmware image.
fn diagnostic(i: u16) -> u16 {
    match i {
        0..=15 => 0x8000 >> i,
        16..=23 => 2 << (i - 16),
        24..=42 => [0, 15, 1024, 512, 320, 1024, 512, 64, 125, 126, 126, 123, 124, 125, 123, 124, 2, 32, 48][usize::from(i - 24)],
        43..=170 => {
            // Sine in units of 1/256. An approximation of pi to three
            // decimal places reproduces all samples except number 65.
            let n = i - 43;
            let x = f64::from(n) * 3141.0 / 64000.0;
            if n == 65 { (-13i16) as u16 } else { (256.0 * x.sin()).round() as i16 as u16 }
        }
        171..=175 => [43, 127, 32, 255, 0xff00][usize::from(i - 171)],
        176..=895 => {
            // Each sector occupies 68 words per page. Start a fresh page
            // when the next row would straddle a page boundary.
            let at = (i - 176) % 360;
            let (r, col) = (at / 20 + 1, at % 20);
            let start = |r: u16| r * (r - 1) / 2 - match r { 1..=11 => 0, 12..=15 => 66, _ => 120 };
            match col {
                0 => (start((r + 1).min(18)) + r.min(17)).wrapping_sub(68),
                n if n <= r => start(r) + n - 1,
                n if n == r + 1 => start(r).wrapping_add(if i < 536 { 68 } else { 0u16.wrapping_sub(340) }),
                _ => 0,
            }
        }
        0x380..=0x38b => match i {
            0x381 => 536,
            _ if i & 1 == 1 => 176,
            _ => (0x38a - i) * 34,
        },
        0x38c..=0x399 => [254, 0xff07, 2, 255, 248, 7, 254, 238, 2047, 512, 239, 0xf800, 1792, 238][usize::from(i - 0x38c)],
        0x39c..=0x3c9 => {
            let odd = i < 0x3b2;
            let n = i - if odd { 0x39c } else { 0x3b2 };
            let (x, y) = direction(n / 2);
            if n & 1 == 1 { x as u16 } else { (y + (x >> 1) + i16::from(odd && x > 0)) as u16 }
        }
        0x3ca..=0x3cb => 0,
        0x3cc..=0x3d1 => (i - 0x3cc) * 68,
        _ => 0xffff,
    }
}

#[cfg(test)]
#[path = "dsp3_tests.rs"]
mod tests;
