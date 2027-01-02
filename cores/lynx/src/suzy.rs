//! Suzy, including the sprite engine, math registers and handheld controls.
//! Each sprite list runs when the CPU yields the bus. Charge the work against
//! the CPU clock and bound both source traversal and destination expansion.

use super::{HEIGHT, WIDTH};
use retro::pad;
use savestate::state;

pub const BUDGET: u32 = 262_144;

#[derive(Clone)]
pub(super) struct Suzy {
    regs: [u8; 256],
    palette: [u8; 8],
    math_error: bool,
    math_busy: u8,
    pub exhausted: bool,
}

state!(Suzy {
    regs,
    palette,
    math_error,
    math_busy,
    exhausted
});

impl Suzy {
    pub fn new() -> Self {
        let mut regs = [0; 256];
        regs[0x92] = 8; // normal orientation
        regs[0x28] = 0x7f;
        regs[0x2a] = 0x7f;
        Self {
            regs,
            palette: [0; 8],
            math_error: false,
            math_busy: 0,
            exhausted: false,
        }
    }

    pub fn valid(&self) -> bool {
        self.math_busy <= 25
    }

    pub fn tick(&mut self) {
        self.math_busy = self.math_busy.saturating_sub(1);
    }

    pub fn set_pad(&mut self, pad: u32) {
        let held = |mask| u8::from(pad & mask != 0);
        self.regs[0xb0] = (held(pad::UP) << 7)
            | (held(pad::DOWN) << 6)
            | (held(pad::LEFT) << 5)
            | (held(pad::RIGHT) << 4)
            | (held(pad::L1 | pad::SELECT) << 3)
            | (held(pad::R1) << 2)
            | (held(pad::EAST) << 1)
            | held(pad::SOUTH);
        self.regs[0xb1] = held(pad::START);
    }

    pub fn read(&self, port: u8) -> u8 {
        match port {
            0x88 => 1,
            0x92 => {
                (u8::from(self.math_busy != 0) << 7)
                    | (u8::from(self.math_error) << 6)
                    | (self.regs[0x92] & 0x1a)
                    | (self.regs[0x91] & 1)
            }
            0xb0 if self.regs[0x92] & 8 == 0 => {
                let buttons = self.regs[0xb0];
                (buttons & 15) | ((buttons & 0x50) << 1) | ((buttons & 0xa0) >> 1)
            }
            0xb2 | 0xb3 => 0xff, // no cartridge
            _ => self.regs[port as usize],
        }
    }

    fn word(&self, i: usize) -> u16 {
        u16::from_le_bytes([self.regs[i], self.regs[i + 1]])
    }

    fn long(&self, i: usize) -> u32 {
        u32::from(self.word(i)) | (u32::from(self.word(i + 2)) << 16)
    }

    fn set_word(&mut self, i: usize, value: u16) {
        self.regs[i..i + 2].copy_from_slice(&value.to_le_bytes());
    }

    fn set_long(&mut self, i: usize, value: u32) {
        self.regs[i..i + 4].copy_from_slice(&value.to_le_bytes());
    }

    pub fn write(&mut self, port: u8, value: u8) {
        if matches!(port, 0xb0..=0xb3) {
            return;
        }
        let i = usize::from(port);
        self.regs[i] = value;
        if port < 0x80 && port & 1 == 0 {
            self.regs[i + 1] = 0;
        }
        match port {
            0x55 => {
                // AB × CD -> EFGH, optionally accumulated in JKLM.
                let a = self.word(0x54);
                let b = self.word(0x52);
                let product = if self.regs[0x92] & 0x80 != 0 {
                    (i32::from(a as i16) * i32::from(b as i16)) as u32
                } else {
                    u32::from(a) * u32::from(b)
                };
                self.set_long(0x60, product);
                if self.regs[0x92] & 0x40 != 0 {
                    let (sum, carry) = self.long(0x6c).overflowing_add(product);
                    self.math_error |= carry;
                    self.set_long(0x6c, sum);
                }
                self.math_busy = if self.regs[0x92] & 0xc0 == 0 { 3 } else { 4 };
            }
            0x63 => {
                // EFGH / NP -> ABCD, remainder in JKLM.
                let dividend = self.long(0x60);
                let divisor = u32::from(self.word(0x56));
                self.math_error = divisor == 0;
                self.set_long(0x52, dividend.checked_div(divisor).unwrap_or(u32::MAX));
                self.set_long(0x6c, dividend.checked_rem(divisor).unwrap_or(0));
                self.math_busy = ((176 + 14 * (divisor.leading_zeros() - 16)).div_ceil(16)) as u8;
            }
            0x6c => self.math_error = false,
            0x91 => self.regs[0x92] &= !2,
            _ => {}
        }
    }

    pub fn paint(&mut self, ram: &mut [u8]) -> u32 {
        if self.regs[0x90] & self.regs[0x91] & 1 == 0 {
            return 0;
        }
        let mut cost = 0;
        let mut line = Vec::new();
        // A zero high byte terminates the SCB chain. Even skipped sprites
        // cost five reads, so a circular list cannot lock up the host.
        while self.regs[0x11] != 0 && cost < BUDGET {
            let start = self.word(0x10);
            self.set_word(0x2c, start);
            let mut cursor = start;
            let mut byte = || {
                let value = ram[cursor as usize];
                cursor = cursor.wrapping_add(1);
                value
            };
            for i in [0x80, 0x81, 0x82, 0x10, 0x11] {
                self.regs[i] = byte();
            }
            cost += 5;
            let ctrl = self.regs[0x81];
            if ctrl & 4 == 0 {
                let fields = [6, 10, 12, 14][usize::from((ctrl >> 4) & 3)];
                for dest in &mut self.regs[0x12..0x12 + fields] {
                    *dest = byte();
                }
                if ctrl & 8 == 0 {
                    self.palette.fill_with(byte);
                }
                cost += fields as u32 + 8;
                let mut sprite = Sprite::from_regs(self);
                sprite.draw(self, ram, &mut line, &mut cost);
                self.set_word(0x18, sprite.width);
                self.set_word(0x1a, sprite.height);
                self.set_word(0x12, sprite.source);
                let everon = self.regs[0x91] & 4 != 0;
                if everon || (sprite.collide && sprite.kind != 0) {
                    let at = start.wrapping_add(self.word(0x24)) as usize;
                    ram[at] = sprite.hit | if everon && !sprite.visible { 0x80 } else { 0 };
                }
            }
            if self.regs[0x92] & 2 != 0 {
                break;
            }
        }
        self.regs[0x91] &= !1;
        self.exhausted |= cost >= BUDGET;
        cost.min(BUDGET)
    }
}

struct Sprite {
    kind: u8,
    collide: bool,
    number: u8,
    video: u16,
    collisions: u16,
    source: u16,
    width: u16,
    height: u16,
    hit: u8,
    visible: bool,
}

impl Sprite {
    fn from_regs(s: &Suzy) -> Self {
        let kind = s.regs[0x80] & 7;
        Self {
            kind,
            collide: !matches!(kind, 1 | 5) && (s.regs[0x82] | s.regs[0x92]) & 0x20 == 0,
            number: s.regs[0x82] & 15,
            video: s.word(0x08),
            collisions: s.word(0x0a),
            source: s.word(0x12),
            width: s.word(0x18),
            height: s.word(0x1a),
            hit: 0,
            visible: false,
        }
    }

    fn draw(&mut self, s: &Suzy, ram: &mut [u8], line: &mut Vec<u8>, cost: &mut u32) {
        let (mode, ctrl) = (s.regs[0x80], s.regs[0x81]);
        let depth = usize::from(1 + (mode >> 6));
        let reload = (ctrl >> 4) & 3;
        let stretch = if reload >= 2 { s.word(0x1c) } else { 0 };
        let tilt = if reload == 3 {
            i32::from(s.word(0x1e) as i16)
        } else {
            0
        };
        let origin_x = i32::from(s.word(0x14).wrapping_sub(s.word(4)) as i16);
        let origin_y = i32::from(s.word(0x16).wrapping_sub(s.word(6)) as i16);
        // SE -> NE -> NW -> SW. An offset of one advances a quadrant.
        let first = [0, 3, 1, 2][usize::from(ctrl & 3)];
        let direction = |q| {
            let left = (q >= 2) ^ (mode & 0x20 != 0);
            let up = (q == 1 || q == 2) ^ (mode & 0x10 != 0);
            (if left { -1 } else { 1 }, if up { -1 } else { 1 })
        };
        let (initial_x, initial_y) = direction(first);
        for quadrant in 0..4 {
            let (dx, dy) = direction((first + quadrant) % 4);
            let mut pos = (origin_x + if dx == initial_x { 0 } else { dx }) << 8;
            let mut y = origin_y + if dy == initial_y { 0 } else { dy };
            let mut vertical = if dy > 0 {
                u32::from(s.word(0x2a) & 255)
            } else {
                0
            };
            while *cost < BUDGET {
                let count = ram[self.source as usize];
                let data = self.source.wrapping_add(1);
                self.source = self.source.wrapping_add(u16::from(count));
                *cost += 1;
                match count {
                    0 => return,
                    1 => break,
                    _ => {}
                }
                let bits = Bits {
                    ram,
                    base: data,
                    bit: 0,
                    end: usize::from(count - 1) * 8,
                };
                bits.decode(line, depth, ctrl & 0x80 != 0);
                *cost += u32::from(count) + line.len() as u32;
                vertical += u32::from(self.height);
                let rows = vertical >> 8;
                vertical &= 255;
                for _ in 0..rows {
                    if *cost >= BUDGET {
                        return;
                    }
                    *cost += 1;
                    if (0..HEIGHT as i32).contains(&y) {
                        let mut x = pos >> 8;
                        let mut horizontal = if dx > 0 {
                            u32::from(s.word(0x28) & 255)
                        } else {
                            0
                        };
                        for &index in line.iter() {
                            if *cost >= BUDGET || (dx > 0 && x >= WIDTH as i32) || (dx < 0 && x < 0)
                            {
                                break;
                            }
                            *cost += 1;
                            horizontal += u32::from(self.width);
                            let copies = (horizontal >> 8) as i32;
                            horizontal &= 255;
                            let pen =
                                s.palette[usize::from(index >> 1)] >> (4 - (index & 1) * 4) & 15;
                            let end = x + dx * copies;
                            // Intersect before expanding a run, so clipped
                            // pixels don't cause a scale-dependent slowdown.
                            let range = if dx > 0 { x..end } else { end + 1..x + 1 };
                            for px in range.start.max(0)..range.end.min(WIDTH as i32) {
                                self.pixel(ram, px as u16, y as u16, pen);
                                *cost += 1;
                            }
                            x = end;
                        }
                    }
                    y += dy;
                    pos = pos.wrapping_add(tilt);
                    self.width = self.width.wrapping_add(stretch);
                }
                if s.regs[0x92] & 0x10 != 0 {
                    self.height = self.height.wrapping_add(stretch.wrapping_mul(rows as u16));
                }
            }
        }
    }

    fn pixel(&mut self, ram: &mut [u8], x: u16, y: u16, pen: u8) {
        self.visible = true;
        if pen == 0 && self.kind > 1 {
            return;
        }
        let offset = y * 80 + x / 2;
        let shift = if x & 1 == 0 { 4 } else { 0 };
        let keep = !(15u8 << shift);
        if pen != 15 || !matches!(self.kind, 2 | 3) {
            let byte = &mut ram[self.video.wrapping_add(offset) as usize];
            if self.kind == 6 {
                *byte ^= pen << shift;
            } else {
                *byte = (*byte & keep) | (pen << shift);
            }
        }
        let shadow = pen == 14 && matches!(self.kind, 0 | 2 | 6 | 7);
        if self.collide && !shadow {
            let byte = &mut ram[self.collisions.wrapping_add(offset) as usize];
            if self.kind != 0 {
                self.hit = self.hit.max((*byte >> shift) & 15);
            }
            *byte = (*byte & keep) | (self.number << shift);
        }
    }
}

/// MSB-first bitstream constrained to a single sprite data line.
struct Bits<'a> {
    ram: &'a [u8],
    base: u16,
    bit: usize,
    end: usize,
}

impl Bits<'_> {
    fn take(&mut self, count: usize) -> Option<u8> {
        if self.bit + count > self.end {
            return None;
        }
        let mut value = 0;
        for _ in 0..count {
            let byte = self.ram[self.base.wrapping_add((self.bit / 8) as u16) as usize];
            value = (value << 1) | ((byte >> (7 - (self.bit & 7))) & 1);
            self.bit += 1;
        }
        Some(value)
    }

    fn decode(mut self, out: &mut Vec<u8>, depth: usize, literal: bool) {
        out.clear();
        if literal {
            while let Some(index) = self.take(depth) {
                out.push(index);
            }
            return;
        }
        while let Some(header) = self.take(5) {
            if header == 0 {
                break;
            }
            let count = usize::from(header & 15) + 1;
            if header & 16 != 0 {
                for _ in 0..count {
                    let Some(index) = self.take(depth) else {
                        return;
                    };
                    out.push(index);
                }
            } else {
                let Some(index) = self.take(depth) else {
                    return;
                };
                out.resize(out.len() + count, index);
            }
        }
    }
}
