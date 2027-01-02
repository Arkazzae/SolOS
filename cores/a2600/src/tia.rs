//! Television Interface Adaptor. A line has 68 blank and 160 visible
//! color clocks. The guest writes the graphics registers as the beam moves.

use crate::{FIRE, HEIGHT, WIDTH};
use savestate::state;

const P0: u8 = 1;
const P1: u8 = 2;
const M0: u8 = 4;
const M1: u8 = 8;
const BALL: u8 = 16;
const FIELD: u8 = 32;

/// One pair of bits per CX register, ordered D6 then D7.
const COLLISIONS: [u16; 64] = {
    let pairs = [
        M0 | P0,
        M0 | P1,
        M1 | P1,
        M1 | P0,
        P0 | BALL,
        P0 | FIELD,
        P1 | BALL,
        P1 | FIELD,
        M0 | BALL,
        M0 | FIELD,
        M1 | BALL,
        M1 | FIELD,
        0,
        BALL | FIELD,
        M0 | M1,
        P0 | P1,
    ];
    let mut table = [0; 64];
    let mut mask = 0;
    while mask < 64 {
        let mut bit = 0;
        while bit < pairs.len() {
            if pairs[bit] != 0 && mask as u8 & pairs[bit] == pairs[bit] {
                table[mask] |= 1 << bit;
            }
            bit += 1;
        }
        mask += 1;
    }
    table
};

/// Approximate NTSC hue offsets and luma ramp. Bit zero is disconnected.
const PALETTE: [u16; 128] = {
    let chroma = [
        [0, 0, 0],
        [20, 12, -60],
        [51, 0, -58],
        [70, -18, -43],
        [76, -30, -15],
        [65, -38, 29],
        [40, -36, 67],
        [1, -24, 92],
        [-33, -10, 98],
        [-62, 8, 84],
        [-71, 23, 55],
        [-69, 34, 20],
        [-58, 39, -18],
        [-36, 38, -47],
        [-13, 31, -65],
        [8, 21, -71],
    ];
    const fn clamp(v: i32) -> u16 {
        if v < 0 {
            0
        } else if v > 255 {
            255
        } else {
            v as u16
        }
    }
    let mut colors = [0; 128];
    let mut i = 0;
    while i < 128 {
        let hue = i / 8;
        let level = i & 7;
        let luma = if hue == 0 {
            [0, 50, 86, 122, 156, 190, 220, 250][level]
        } else {
            [48, 77, 104, 131, 157, 181, 205, 228][level]
        };
        let [r, g, b] = chroma[hue];
        colors[i] = (clamp(luma + r) >> 3) << 11 | (clamp(luma + g) >> 2) << 5 | (clamp(luma + b) >> 3);
        i += 1;
    }
    colors
};

#[derive(Clone)]
pub(super) struct Tia {
    regs: [u8; 45],
    positions: [u8; 5],
    delayed: [u8; 3],
    collisions: u16,
    fire_latched: [bool; 2],
    horizontal: u16,
    line: u16,
    top: u16,
    sync_seen: bool,
    hmove_blank: bool,
    pub wait: bool,
    // These two fields only control the caller's current run_frame.
    pub completed: bool,
    budget: u16,
}

state!(Tia { regs, positions, delayed, collisions, fire_latched, horizontal, line, top, sync_seen, hmove_blank, wait });

impl Default for Tia {
    fn default() -> Self {
        Self {
            regs: [0; 45],
            positions: [0; 5],
            delayed: [0; 3],
            collisions: 0,
            fire_latched: [false; 2],
            horizontal: 0,
            line: 0,
            top: 40,
            sync_seen: false,
            hmove_blank: false,
            wait: false,
            completed: false,
            budget: 0,
        }
    }
}

/// Offset into the copy currently under the beam. A copy starts 16,
/// 32 or 64 clocks from the original depending on the NUSIZ mode.
fn copy_offset(mode: u8, distance: u8) -> u8 {
    match mode {
        1 if distance >= 16 => distance - 16,
        2 if distance >= 32 => distance - 32,
        3 if (16..48).contains(&distance) => distance % 16,
        4 if distance >= 64 => distance - 64,
        6 if (32..96).contains(&distance) => distance % 32,
        _ => distance,
    }
}

fn scale(mode: u8) -> u8 {
    match mode {
        5 => 1,
        7 => 2,
        _ => 0,
    }
}

fn distance(x: u8, start: u8) -> u8 {
    if x < start { (160 - start) + x } else { x - start }
}

impl Tia {
    pub fn valid(&self) -> bool {
        self.horizontal < 228
            && self.horizontal.is_multiple_of(3)
            && self.line < 342
            && self.top <= 80
            && self.positions.iter().all(|&x| x < 160)
    }

    pub fn begin_frame(&mut self, pads: [u16; 2]) {
        self.completed = false;
        // A bad cartridge can strobe VSYNC or RSYNC continuously. Limit
        // physical cycles independently of either software counter.
        self.budget = 342 * 76;
        self.latch(pads);
    }

    fn latch(&mut self, pads: [u16; 2]) {
        for (latched, pad) in self.fire_latched.iter_mut().zip(pads) {
            *latched = self.regs[1] & 0x40 != 0 && (*latched || pad & FIRE != 0);
        }
    }

    pub fn read(&self, reg: u8, bus: u8, pads: [u16; 2]) -> u8 {
        match reg {
            0..=7 => (bus & 0x3f) | (((self.collisions >> (reg * 2)) & 3) as u8) << 6,
            8..=11 => (bus & 0x7f) | if self.regs[1] & 0x80 == 0 { 0x80 } else { 0 },
            12 | 13 => {
                let i = usize::from(reg & 1);
                let pressed = self.fire_latched[i] || pads[i] & FIRE != 0;
                bus & 0x7f | if pressed { 0 } else { 0x80 }
            }
            _ => bus,
        }
    }

    fn lock_missile(&mut self, i: usize) {
        let half = 4 << scale(self.regs[4 + i] & 7);
        self.positions[2 + i] = (self.positions[i] + half) % 160;
    }

    pub fn write(&mut self, reg: u8, data: u8, pads: [u16; 2]) {
        let i = usize::from(reg);
        if i >= self.regs.len() {
            return;
        }
        let old = self.regs[i];
        self.regs[i] = data;
        match reg {
            0 if old & 2 == 0 && data & 2 != 0 => {
                // A short startup period before the first sync is not a frame.
                if !self.sync_seen || self.line >= 160 {
                    self.completed |= self.line >= 160;
                    self.sync_seen = true;
                    self.line = 0;
                    self.top = 40;
                }
            }
            1 => {
                self.latch(pads);
                if old & 2 != 0 && data & 2 == 0 && (10..=80).contains(&self.line) {
                    self.top = self.line;
                }
            }
            2 => self.wait = self.horizontal != 0,
            3 => self.horizontal = 0,
            // RESP0, RESP1, RESM0, RESM1, RESBL. Their pulse occurs in
            // the bus cycle just completed, five clocks before a player
            // becomes visible and four before a missile or ball.
            0x10..=0x14 => {
                let start = (self.horizontal + 225) % 228;
                let player = u16::from(i < 0x12);
                self.positions[i - 0x10] =
                    if start < 68 { (2 + player) as u8 } else { ((start - 68 + 4 + player) % 160) as u8 };
            }
            0x1b => self.delayed[1] = self.regs[0x1c],
            0x1c => {
                self.delayed[0] = self.regs[0x1b];
                self.delayed[2] = self.regs[0x1f];
            }
            0x28 | 0x29 if (data | old) & 2 != 0 => self.lock_missile(i & 1),
            0x2a => {
                for (j, x) in self.positions.iter_mut().enumerate() {
                    let delta = (self.regs[0x20 + j] as i8) >> 4;
                    *x = (i16::from(*x) - i16::from(delta)).rem_euclid(160) as u8;
                }
                self.hmove_blank = self.horizontal <= 68;
            }
            0x2b => self.regs[0x20..0x25].fill(0),
            0x2c => self.collisions = 0,
            _ => {}
        }
    }

    fn playfield(&self, x: u8) -> bool {
        let mut bit = (x / 4) % 20;
        if x >= 80 && self.regs[0x0a] & 1 != 0 {
            bit = 19 - bit;
        }
        match bit {
            0..=3 => self.regs[0x0d] & (0x10 << bit) != 0,
            4..=11 => self.regs[0x0e] & (0x80 >> (bit - 4)) != 0,
            _ => self.regs[0x0f] & (1 << (bit - 12)) != 0,
        }
    }

    fn objects(&self, i: usize, x: u8) -> u8 {
        let size = self.regs[4 + i];
        let mode = size & 7;
        let graphic = if self.regs[0x25 + i] & 1 != 0 { self.delayed[i] } else { self.regs[0x1b + i] };
        let mut bits = 0;
        if graphic != 0 {
            let column = copy_offset(mode, distance(x, self.positions[i])) >> scale(mode);
            if column < 8 {
                let mask = if self.regs[0x0b + i] & 8 == 0 { 0x80 >> column } else { 1 << column };
                if graphic & mask != 0 {
                    bits |= P0 << i;
                }
            }
        }
        if self.regs[0x1d + i] & 2 != 0 && self.regs[0x28 + i] & 2 == 0 {
            let width = 1 << ((size >> 4) & 3);
            if copy_offset(mode, distance(x, self.positions[i + 2])) < width {
                bits |= M0 << i;
            }
        }
        bits
    }

    fn pixel(&mut self, x: u8) -> u16 {
        let control = self.regs[0x0a];
        let mut mask = self.objects(0, x) | self.objects(1, x);
        if self.playfield(x) {
            mask |= FIELD;
        }
        let ball = if self.regs[0x27] & 1 != 0 { self.delayed[2] } else { self.regs[0x1f] };
        if ball & 2 != 0 && distance(x, self.positions[4]) < 1 << ((control >> 4) & 3) {
            mask |= BALL;
        }
        self.collisions |= COLLISIONS[usize::from(mask)];
        let field = mask & (BALL | FIELD) != 0;
        let color = if control & 4 != 0 && field {
            self.regs[8]
        } else if mask & (P0 | M0) != 0 {
            self.regs[6]
        } else if mask & (P1 | M1) != 0 {
            self.regs[7]
        } else if mask & FIELD != 0 && control & 2 != 0 {
            self.regs[6 + usize::from(x >= 80)]
        } else if field {
            self.regs[8]
        } else {
            self.regs[9]
        };
        PALETTE[usize::from(color >> 1)]
    }

    pub fn tick(&mut self, pixels: &mut [u16]) {
        self.budget = self.budget.saturating_sub(1);
        self.completed |= self.budget == 0;
        let y = self.line.wrapping_sub(self.top) as usize;
        if self.horizontal >= 66 {
            for clock in self.horizontal.max(68)..self.horizontal + 3 {
                let x = (clock - 68) as u8;
                let blank = (self.regs[0] | self.regs[1]) & 2 != 0 || (self.hmove_blank && x < 8);
                // Collisions can also occur outside the displayed crop.
                let color = if blank { 0 } else { self.pixel(x) };
                if y < HEIGHT {
                    pixels[y * WIDTH + usize::from(x)] = color;
                }
            }
        }
        self.horizontal += 3;
        if self.horizontal == 228 {
            self.wait = false;
            self.horizontal = 0;
            self.hmove_blank = false;
            self.line += 1;
            if self.line == 342 || (!self.sync_seen && self.line == 262) {
                self.completed = true;
                self.line = 0;
                self.top = 40;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playfield_bit_order_reflection_score_and_priority() {
        let mut tia = Tia::default();
        for (reg, data) in [(6, 0x4a), (7, 0x8c), (8, 0x7e), (0x0d, 0x10), (0x0e, 0x80), (0x0f, 1)] {
            tia.write(reg, data, [0; 2]);
        }
        for x in 0..160 {
            assert_eq!(tia.playfield(x), matches!((x / 4) % 20, 0 | 4 | 12));
        }
        tia.write(0x0a, 3, [0; 2]); // reflection and score
        assert_eq!(tia.pixel(0), PALETTE[0x4a / 2]);
        assert_eq!(tia.pixel(159), PALETTE[0x8c / 2]);
        assert_eq!(tia.pixel(80), 0);
        tia.write(0x1b, 0x80, [0; 2]);
        tia.write(0x0a, 4, [0; 2]);
        assert_eq!(tia.pixel(0), PALETTE[0x7e / 2]);
        tia.write(0x0a, 0, [0; 2]);
        assert_eq!(tia.pixel(0), PALETTE[0x4a / 2]);
    }

    #[test]
    fn players_and_missiles_repeat_only_at_the_selected_offsets() {
        let mut tia = Tia::default();
        tia.write(0x1b, 0x80, [0; 2]);
        tia.write(0x1d, 2, [0; 2]);
        for (mode, offsets) in [
            (0, &[0][..]),
            (1, &[0, 16]),
            (2, &[0, 32]),
            (3, &[0, 16, 32]),
            (4, &[0, 64]),
            (5, &[0]),
            (6, &[0, 32, 64]),
            (7, &[0]),
        ] {
            tia.write(4, mode | 0x10, [0; 2]);
            for x in 0..160 {
                let bits = tia.objects(0, x);
                let wide = match mode {
                    5 => 2,
                    7 => 4,
                    _ => 1,
                };
                assert_eq!(bits & P0 != 0, offsets.iter().any(|&a| (a..a + wide).contains(&x)));
                assert_eq!(bits & M0 != 0, offsets.iter().any(|&a| (a..a + 2).contains(&x)));
            }
        }
        tia.write(4, 0, [0; 2]);
        tia.write(0x0b, 8, [0; 2]);
        assert_eq!(tia.objects(0, 7), P0);
        tia.write(0x28, 2, [0; 2]); // missile is hidden while attached
        assert_eq!(tia.objects(0, 4), 0);
        tia.write(0x28, 0, [0; 2]);
        assert_eq!(tia.objects(0, 4), M0);
    }

    #[test]
    fn moving_objects_wrap_and_motion_clear_leaves_them_in_place() {
        let mut tia = Tia::default();
        tia.write(0x10, 0, [0; 2]); // near end of visible scan
        assert_eq!(tia.positions[0], 2);
        tia.horizontal = 12;
        tia.write(0x11, 0, [0; 2]);
        assert_eq!(tia.positions[1], 3);
        tia.write(0x20, 0x70, [0; 2]);
        tia.write(0x21, 0x80, [0; 2]);
        tia.write(0x2a, 0, [0; 2]);
        assert_eq!(tia.positions, [155, 11, 0, 0, 0]);
        tia.write(0x2b, 0, [0; 2]);
        tia.write(0x2a, 0, [0; 2]);
        assert_eq!(tia.positions, [155, 11, 0, 0, 0]);
    }

    #[test]
    fn delayed_players_and_ball_follow_writes_to_the_opposite_register() {
        let mut tia = Tia::default();
        for reg in 0x25..=0x27 {
            tia.write(reg, 1, [0; 2]);
        }
        tia.write(0x1f, 2, [0; 2]);
        tia.write(0x1b, 0x80, [0; 2]);
        assert_eq!(tia.objects(0, 0), 0);
        tia.write(0x1c, 0x80, [0; 2]);
        assert_eq!(tia.objects(0, 0), P0);
        assert_eq!(tia.objects(1, 0), 0);
        tia.pixel(0);
        assert_ne!(tia.read(2, 0, [0; 2]) & 0x40, 0);
        tia.write(0x1b, 0, [0; 2]);
        assert_eq!(tia.objects(1, 0), P1);
    }

    #[test]
    fn collision_latches_survive_priority_and_clear_only_on_cxclr() {
        let mut tia = Tia::default();
        for reg in 0x1b..=0x1f {
            tia.write(reg, 0xff, [0; 2]);
        }
        tia.write(0x0d, 0x10, [0; 2]);
        tia.write(0x0a, 4, [0; 2]);
        tia.pixel(0);
        tia.pixel(100);
        for reg in 0..8 {
            let expected = if reg == 6 { 0x80 } else { 0xc0 };
            assert_eq!(tia.read(reg, 0x2a, [0; 2]), expected | 0x2a);
        }
        tia.write(0x2c, 0, [0; 2]);
        assert_eq!(tia.collisions, 0);
    }

    #[test]
    fn trigger_latch_keeps_short_presses_until_disabled() {
        let mut tia = Tia::default();
        tia.write(1, 0x40, [0, FIRE]);
        tia.begin_frame([0, 0]);
        assert_eq!(tia.read(13, 0, [0, 0]), 0);
        assert_eq!(tia.read(12, 0, [0, 0]), 0x80);
        tia.write(1, 0, [0, 0]);
        assert_eq!(tia.read(13, 0, [0, 0]), 0x80);
    }
}
