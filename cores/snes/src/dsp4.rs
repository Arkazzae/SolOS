//! Top Gear 3000's DSP-4, without its µPD77C25 image. The protocol and
//! fixed-point arithmetic follow the firmware measurements in
//! https://github.com/MaChInEgUn3/tg3000-decomp/blob/efb5c13c2d627dd12fec9feb0c22238ad67c839b/docs/DECISIONS.md
//! (the dsp4-01, -07, -08, -09 and two-race experiments).
//!
//! Transfers are little-endian words, including the command. A stream
//! alternates between requests and results many times before it ends.
//! A write during the reply skips a byte (used to take just half a
//! product). Like DSP-1, the chip answers without waiting for cycles.

use savestate::{BadState, State, state};

#[path = "dsp4_sprites.rs"]
mod sprites;
use sprites::Sprites;

const END: u16 = 0x8000;
const FORK: u16 = 0x8001;
// Two window tables of at most a screen each. Cap malformed projections
// before they can generate more lines than the display can use.
const MAX_LINES: i32 = 256;
const MAX_WORDS: usize = 2 + 4 * MAX_LINES as usize;

#[derive(Clone, Default)]
struct Reply {
    words: Vec<u16>,
    byte: usize,
}

impl State for Reply {
    fn save(&self, out: &mut Vec<u8>) {
        self.byte.save(out);
        self.words.len().save(out);
        for word in &self.words {
            word.save(out);
        }
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        self.byte.load(input)?;
        let mut len = 0usize;
        len.load(input)?;
        if len > MAX_WORDS {
            return Err(BadState);
        }
        self.words.resize(len, 0);
        for word in &mut self.words {
            word.load(input)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct Dsp4 {
    low: Option<u8>,
    reply: Reply,
    command: Option<u16>,
    params: [i16; 45],
    received: usize,
    header: bool,
    first: bool,
    blends: u8,
    road: Road,
    windows: [Window; 2],
    sprites: Sprites,
}

state!(Dsp4 {
    low,
    reply,
    command,
    params,
    received,
    header,
    first,
    blends,
    road,
    windows,
    sprites
});

impl Dsp4 {
    pub fn new() -> Self {
        Self {
            low: None,
            reply: Reply::default(),
            command: None,
            params: [0; 45],
            received: 0,
            header: false,
            first: false,
            blends: 0,
            road: Road::default(),
            windows: [Window::default(); 2],
            sprites: Sprites::default(),
        }
    }

    pub fn read_status(&self) -> u8 {
        // RQM, DRS between the low and high bytes. DR always holds a word.
        0x80 | if self.low.is_some() || self.reply.byte & 1 != 0 {
            0x10
        } else {
            0
        }
    }

    pub fn peek_data(&self) -> u8 {
        let i = self.reply.byte;
        self.reply
            .words
            .get(i / 2)
            .map_or(0xff, |word| word.to_le_bytes()[i & 1])
    }

    pub fn read_data(&mut self) -> u8 {
        let value = self.peek_data();
        if !self.reply.words.is_empty() {
            self.reply.byte += 1;
            if self.reply.byte == self.reply.words.len() * 2 {
                self.reply.byte = 0;
                self.reply.words.clear();
            }
        }
        value
    }

    pub fn write_data(&mut self, byte: u8) {
        if !self.reply.words.is_empty() {
            self.read_data();
        } else if let Some(lo) = self.low.take() {
            self.word(u16::from_le_bytes([lo, byte]));
        } else {
            self.low = Some(byte);
        }
    }

    // Words required for the current batch, excluding the command.
    fn needed(&self) -> usize {
        match self.command {
            Some(0) => 2,
            Some(0x0a) => 3,
            Some(0x11) => 4,
            Some(8) if self.header => 45,
            Some(8) => 9,
            Some(0x0f | 0x10) if self.blends > 0 => 2,
            Some(1 | 0x0d) if self.header => 15,
            Some(0x0f) if self.header => 16,
            Some(7) if self.header => 11,
            Some(0x10) if self.header => 12,
            Some(7 | 0x10) => 6,
            Some(1 | 0x0d | 0x0f) if self.params[0] as u16 == FORK => 4,
            Some(0x0d) if self.first => 6,
            Some(1 | 0x0f) if self.first => 7,
            Some(1 | 0x0d | 0x0f) => 4,
            _ => 0,
        }
    }

    // A reply may be partially read while its stream is still open.
    fn valid_reply(&self) -> bool {
        let n = self.reply.words.len();
        if n == 0 {
            return self.reply.byte == 0;
        }
        if n > MAX_WORDS
            || self.reply.byte >= 2 * n
            || self.received != 0
            || self.low.is_some()
            || self.header
        {
            return false;
        }
        match self.command {
            None => matches!(n, 1..=4 | 16),
            Some(8) if self.first => n == 1,
            Some(8) => n >= 2 && n.is_multiple_of(2),
            Some(9) => matches!(n, 1 | 4 | 7),
            Some(1 | 7 | 0x0d | 0x0f | 0x10) if !self.first => {
                let prefix = if matches!(self.command, Some(7 | 0x10)) {
                    3
                } else {
                    5
                };
                match self.blends {
                    4 => n == prefix,
                    1..=3 => n == 1,
                    _ if matches!(self.command, Some(0x0f | 0x10)) => {
                        n == prefix || n > 1 && (n - 1).is_multiple_of(3)
                    }
                    _ => n >= prefix && (n - prefix).is_multiple_of(3),
                }
            }
            _ => false,
        }
    }

    pub fn valid_state(&self) -> bool {
        let stream = matches!(self.command, Some(1 | 7 | 8 | 0x0d | 0x0f | 0x10));
        self.valid_reply()
            && self.sprites.valid_state()
            && self.sprites.active_command() == self.command.filter(|&c| matches!(c, 9 | 0x0b))
            && matches!(self.command, None | Some(0 | 1 | 7..=10 | 0x0b | 0x0d | 0x0f..=0x11))
            && (!self.header || stream && !self.first)
            && (!self.first || stream)
            && (self.blends == 0
                || self.blends <= 4
                    && !self.header
                    && !self.first
                    && matches!(self.command, Some(0x0f | 0x10)))
            && self.received < self.needed().max(1)
    }

    fn word(&mut self, word: u16) {
        if self.command.is_none() {
            match word {
                1 | 7 | 8 | 0x0d | 0x0f | 0x10 => self.header = true,
                0 | 0x0a | 0x11 => {}
                3 | 5 | 6 | 9 | 0x0b | 0x0e => {
                    if !self.sprites.feed(word, &mut self.reply.words) {
                        self.command = Some(word);
                    }
                    if matches!(word, 3 | 6 | 0x0e) {
                        self.road.round = self.sprites.rounding();
                    }
                    return;
                }
                _ => return,
            }
            self.command = Some(word);
            return;
        }
        let cmd = self.command.unwrap();
        if matches!(cmd, 9 | 0x0b) {
            if self.sprites.feed(word, &mut self.reply.words) {
                self.command = None;
            }
            return;
        }

        // A sentinel is special only in place of a row's distance.
        let stream = matches!(cmd, 1 | 7 | 8 | 0x0d | 0x0f | 0x10);
        if stream && !self.header && self.blends == 0 && self.received == 0 && word == END {
            if cmd == 8 {
                self.reply.words.push(0);
            }
            self.command = None;
            self.first = false;
            return;
        }
        self.params[self.received] = word as i16;
        self.received += 1;
        if self.received < self.needed() {
            return;
        }
        let p = &self.params[..self.received];
        self.received = 0;
        let out = &mut self.reply.words;
        if self.header {
            self.header = false;
            self.first = true;
            if cmd == 8 {
                for (i, win) in self.windows.iter_mut().enumerate() {
                    win.start(p, 2 * i);
                }
                out.push(self.windows[0].pack(self.windows[0].edges));
            } else {
                self.road.start(p, cmd >= 0x0f);
            }
        } else if self.blends != 0 {
            out.push(blend(self.road.colour, p[1], p[0]));
            self.blends -= 1;
            if self.blends == 0 {
                self.road.draw(out);
            }
        } else if cmd == 8 {
            for (i, win) in self.windows.iter_mut().enumerate() {
                win.row(p, 2 * i, out);
            }
            self.first = false;
        } else if stream {
            if p[0] as u16 == FORK && matches!(cmd, 1 | 0x0d | 0x0f) {
                self.road.edge(p);
                return;
            }
            let count = self.road.row(p, matches!(cmd, 7 | 0x10), self.first, out);
            self.first = false;
            out.push(count as u16);
            if cmd >= 0x0f && count > 0 {
                self.blends = 4;
            } else {
                self.road.draw(out);
            }
        } else {
            self.command = None;
            match cmd {
                0 => {
                    let product = i32::from(p[0]) * i32::from(p[1]);
                    out.extend([product as u16, (product >> 16) as u16]);
                }
                0x0a => {
                    // Four signed 4-bit widths per row, in units of 48.
                    for shift in [0, 4, 8, 12] {
                        let edge = |row: i16| ((row << shift) >> 12) * 48;
                        let a = edge(p[1]);
                        out.push((a + project(edge(p[2]) - a, p[0])) as u16);
                    }
                    self.road.round = [out[2], out[3]];
                }
                0x11 => {
                    // The inverse uses a fixed reciprocal, so +48 rounds to 0.
                    let mut row = 0u16;
                    for &edge in p {
                        row = row << 4 | (((i32::from(edge) * 1364) >> 16) as u16 & 15);
                    }
                    out.push(row);
                }
                _ => unreachable!(),
            }
        }
    }
}

fn project(x: i16, distance: i16) -> i16 {
    ((i32::from(x) * i32::from(distance)) >> 15) as i16
}

fn blend(towards: i16, colour: i16, weight: i16) -> u16 {
    let mut result = 0;
    for shift in [0, 5, 10] {
        let a = (towards >> shift) & 31;
        let b = (colour >> shift) & 31;
        let channel = a + project(b - a, weight);
        result |= (channel as u16 & 31) << shift;
    }
    result
}

// The road and window streams both build HDMA tables from bottom to top.
// A hidden row still establishes the start of the next interpolation.
#[derive(Clone, Copy, Default)]
struct Raster {
    address: u16,
    previous: i16,
    limit: i16,
    top: i16,
}
state!(Raster {
    address,
    previous,
    limit,
    top
});

impl Raster {
    fn span(&self, y: i16) -> Span {
        let n = i32::from(self.previous) - i32::from(y);
        let start = i32::from(self.previous.min(self.limit));
        Span {
            skip: i32::from(self.previous) - start,
            count: (start - i32::from(y.max(self.top))).clamp(0, MAX_LINES),
            reciprocal: if n > 0 { 16384 / n } else { 0 },
        }
    }

    fn advance(&mut self, y: i16) {
        self.previous = y;
        self.limit = self.limit.min(y);
    }

    fn address(&mut self) -> u16 {
        let address = self.address;
        self.address = address.wrapping_sub(4);
        address
    }
}

struct Span {
    skip: i32,
    count: i32,
    reciprocal: i32,
}

impl Span {
    // The chip doubles the signed difference before multiplying by 1/n.
    // The 16-bit intermediate wraps on windows far off the road.
    fn interpolate(&self, start: i16, end: i16, j: i32, rounding: u16) -> i16 {
        let step = i32::from(end.wrapping_sub(start).wrapping_mul(2)) * self.reciprocal;
        start.wrapping_add(((step * j + i32::from(rounding >> 1)) >> 15) as i16)
    }
}

#[derive(Clone, Default)]
struct Road {
    // Position and velocity are 16.16. Track curvature and grade are 8.8.
    x: i32,
    elevation: i32,
    dx: i32,
    slope: i32,
    raster: Raster,
    x_origin: i16,
    y_origin: i16,
    depth: i16,
    colour: i16,
    round: [u16; 2],
    // Endpoints and the row's offset survive a pause for four colours.
    start: [i16; 2],
    end: [i16; 2],
    y: i16,
    offset: i16,
}

state!(Road {
    x,
    elevation,
    dx,
    slope,
    raster,
    x_origin,
    y_origin,
    depth,
    colour,
    round,
    start,
    end,
    y,
    offset
});

fn fixed(words: &[i16]) -> i32 {
    (i32::from(words[1]) << 16) | i32::from(words[0] as u16)
}

impl Road {
    fn start(&mut self, header: &[i16], lit: bool) {
        self.colour = if lit { header[0] } else { 0 };
        let h = &header[usize::from(lit)..];
        self.raster = Raster {
            address: h[9] as u16,
            previous: h[1],
            limit: h[2],
            top: h[3],
        };
        self.elevation = fixed(h);
        self.x = fixed(&h[6..]);
        if h.len() == 15 {
            self.slope = fixed(&h[11..]);
            self.dx = fixed(&h[13..]);
        }
        self.depth = h[10];
        self.x_origin = h[8];
        self.y_origin = h[4].wrapping_sub(h[5]).wrapping_add(h[2]);
        self.start = [self.depth, self.x_origin.wrapping_add(h[7])];
    }

    // 8001h moves the road and changes its heading at a fork. The old
    // projected end moves by the projected offset, rounded separately.
    fn edge(&mut self, p: &[i16]) {
        self.x = self
            .x
            .wrapping_sub(self.dx & 0xffff)
            .wrapping_add(i32::from(p[2].wrapping_add(p[3])) << 16);
        self.dx = (self.dx & !0xffff).wrapping_add(i32::from(p[3]) << 16);
        self.start[1] = self.start[1].wrapping_add(project(p[2], p[1]));
    }

    fn row(&mut self, p: &[i16], secondary: bool, first: bool, out: &mut Vec<u16>) -> i32 {
        let distance = p[0];
        let screen_x;
        if secondary {
            // 07h/10h project offsets from the first road's screen points.
            screen_x = p[3].wrapping_add(project(p[4], distance));
            self.y = p[1].wrapping_add(project(p[2], distance));
            out.extend([screen_x as u16, self.y as u16]);
        } else {
            if first {
                self.elevation = self.elevation.wrapping_add(i32::from(p[1]) << 8);
                // The four-way view sends its initial adjustment as 8.8.
                let adjustment = if p.len() == 6 {
                    i32::from(p[2]) << 8
                } else {
                    fixed(&p[2..])
                };
                self.x = self.x.wrapping_add(adjustment);
            }
            let x = (self.x >> 16) as i16;
            let height = (self.elevation >> 16) as i16;
            screen_x = project(x, distance);
            self.y = project(height, distance);
            out.extend([x as u16, screen_x as u16, height as u16, self.y as u16]);
            self.slope = self.slope.wrapping_add(i32::from(p[p.len() - 3]) << 8);
            self.dx = self.dx.wrapping_add(i32::from(p[p.len() - 2]) << 8);
            self.elevation = self.elevation.wrapping_add(self.slope);
            self.x = self.x.wrapping_add(self.dx);
        }
        self.end = [
            project(self.depth, distance),
            self.x_origin.wrapping_add(screen_x),
        ];
        self.offset = p[p.len() - 1];
        self.raster.span(self.y).count
    }

    fn draw(&mut self, out: &mut Vec<u16>) {
        let span = self.raster.span(self.y);
        let base = self
            .y_origin
            .wrapping_sub(self.depth)
            .wrapping_sub(self.raster.previous)
            .wrapping_add(self.offset);
        for j in span.skip..span.skip + span.count {
            let at = |i: usize| span.interpolate(self.start[i], self.end[i], j, self.round[i]);
            let vertical = base.wrapping_add(j as i16).wrapping_add(at(0));
            let horizontal = at(1).clamp(-128, 896);
            out.extend([self.raster.address(), vertical as u16, horizontal as u16]);
        }
        if span.count > 0 {
            self.round = [0x8000; 2];
        }
        self.raster.advance(self.y);
        self.start = self.end;
    }
}

#[derive(Clone, Copy, Default)]
struct Window {
    raster: Raster,
    edges: [i16; 2],
    centre: [i16; 2],
    min: [i16; 2],
    max: [i16; 2],
}
state!(Window {
    raster,
    edges,
    centre,
    min,
    max
});

impl Window {
    fn start(&mut self, h: &[i16], i: usize) {
        self.raster = Raster {
            address: h[20 + i] as u16,
            previous: h[38 + i],
            limit: h[24 + i],
            top: h[28 + i],
        };
        for k in 0..2 {
            self.min[k] = h[4 + i + k];
            self.max[k] = h[i + k];
            self.centre[k] = h[16 + i + k];
            self.edges[k] = self.centre[k]
                .wrapping_sub(h[39])
                .wrapping_add(project(h[41 + i + k], h[36]));
        }
    }

    fn pack(&self, edges: [i16; 2]) -> u16 {
        let clip = |k: usize| {
            let x = edges[k];
            let clipped = if x.wrapping_sub(self.max[k]).wrapping_sub(1) >= 0 {
                self.max[k]
            } else {
                x.max(self.min[k])
            };
            u16::from(clipped as u8)
        };
        clip(0) | clip(1) << 8
    }

    fn row(&mut self, p: &[i16], i: usize, out: &mut Vec<u16>) {
        let y = p[2 + i];
        let span = self.raster.span(y);
        let end = std::array::from_fn(|k| {
            self.centre[k]
                .wrapping_sub(p[3])
                .wrapping_add(project(p[5 + i + k], p[0]))
        });
        out.push(span.count as u16);
        // Both windows follow the second road's x, one edge pair per
        // table. Windows step *before* writing and always round down.
        for j in span.skip + 1..=span.skip + span.count {
            let edges = std::array::from_fn(|k| span.interpolate(self.edges[k], end[k], j, 0));
            out.push(self.raster.address());
            out.push(self.pack(edges));
        }
        self.raster.advance(y);
        self.edges = end;
    }
}

#[cfg(test)]
#[path = "dsp4_tests.rs"]
mod tests;
