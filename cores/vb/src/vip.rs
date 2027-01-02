//! Virtual Image Processor. XP renders eight rows for both eyes at a time.
//! DP independently scans the front pair, including software-drawn frames.

use super::{HEIGHT, QUANTUM, WIDTH};
use savestate::state;

const TIMEERR: u16 = 0x8000;
const XPEND: u16 = 0x4000;
const SBHIT: u16 = 0x2000;
const FRAMESTART: u16 = 0x10;
const GAMESTART: u16 = 8;
const RFBEND: u16 = 4;
const LFBEND: u16 = 2;
const STRIPS: usize = HEIGHT / 8;
const DRAM: usize = 0x20000 / 2;
const WORLDS: usize = 0x3d800 / 2;
const OBJECTS: usize = 0x3e000 / 2;
type Strip = [u16; WIDTH];

#[derive(Clone, Default)]
pub(super) struct Vip {
    mem: Vec<u16>,
    pending: u16,
    enable: u16,
    display: u16,
    brightness: [u16; 4],
    repeat: u16,
    xp: u16,
    groups: [u16; 4],
    palettes: [u16; 8],
    clear: u16,
    front: usize,
    frames: u16,
    status: u16,
    strip: usize,
    delay: u32,
    pulse: u32,
    ready: bool,
    overtime: bool,
}

state!(Vip {
    mem,
    pending,
    enable,
    display,
    brightness,
    repeat,
    xp,
    groups,
    palettes,
    clear,
    front,
    frames,
    status,
    strip,
    delay,
    pulse,
    ready,
    overtime
});

fn signed(value: u16, bits: u32) -> i32 {
    i32::from(((value << (16 - bits)) as i16) >> (16 - bits))
}

fn char_base(index: usize) -> usize {
    // Character banks each occupy the final 8 KiB of a 32 KiB page.
    (index >> 9) * 0x4000 + 0x3000 + (index & 511) * 8
}

fn memory_index(addr: usize) -> Option<usize> {
    match addr {
        0..=0x3ffff => Some(addr >> 1),
        0x78000..=0x7ffff => Some(char_base((addr >> 4) & 2047) + ((addr >> 1) & 7)),
        _ => None,
    }
}

impl Vip {
    pub fn new() -> Self {
        Self {
            mem: vec![0; 0x20000],
            ..Self::default()
        }
    }

    pub fn valid(&self) -> bool {
        self.front <= 1
            && self.strip < STRIPS
            && self.delay < 3_000_000
            && self.pulse <= 1120
            && self.groups.iter().all(|&g| g < 1024)
            && self.brightness.iter().all(|&b| b < 256)
            && self.palettes.iter().all(|&p| p < 256)
            && self.frames < 16
            && self.repeat < 16
            && self.clear <= 3
            && self.display & !0x702 == 0
            && self.xp & !0x1f02 == 0
    }

    pub fn read(&self, addr: u32) -> u16 {
        let a = addr as usize & 0x7fffe;
        if let Some(i) = memory_index(a) {
            return self.mem[i];
        }
        match a {
            0x5f800 => self.pending,
            0x5f802 => self.enable,
            0x5f820 => self.display | self.status | 0x40,
            0x5f824..=0x5f82a => self.brightness[(a - 0x5f824) >> 1],
            0x5f82e => self.repeat,
            0x5f830 => 0xafaf,
            0x5f840 => {
                let mut status = (self.xp & 2) | (u16::from(self.overtime) << 4);
                if self.delay != 0 {
                    status |= (self.strip as u16) << 8 | (4 << (1 - self.front));
                    if self.pulse != 0 {
                        status |= 0x8000;
                    }
                }
                status
            }
            0x5f844 => 2,
            0x5f848..=0x5f84e => self.groups[(a - 0x5f848) >> 1],
            0x5f860..=0x5f86e => self.palettes[(a - 0x5f860) >> 1],
            0x5f870 => self.clear,
            _ => 0,
        }
    }

    pub fn write_byte(&mut self, addr: u32, value: u16) {
        let a = addr as usize & 0x7ffff;
        let shift = (a & 1) * 8;
        if let Some(i) = memory_index(a) {
            self.mem[i] = (self.mem[i] & !(0xff << shift)) | ((value & 255) << shift);
        } else {
            // VIP I/O handles byte stores as a whole halfword transfer.
            self.write(addr, value << shift);
        }
    }

    pub fn write(&mut self, addr: u32, value: u16) {
        let a = addr as usize & 0x7fffe;
        if let Some(i) = memory_index(a) {
            self.mem[i] = value;
            return;
        }
        match a {
            0x5f802 => self.enable = value & 0xe01f,
            0x5f804 => self.pending &= !value,
            0x5f822 => {
                self.display = value & 0x702;
                if value & 1 != 0 {
                    self.pending &= !0x801f;
                    self.enable &= !0x801f;
                    self.status &= 0x80;
                }
            }
            0x5f824..=0x5f82a => self.brightness[(a - 0x5f824) >> 1] = value & 255,
            0x5f82e => self.repeat = value & 15,
            0x5f842 => {
                self.xp = value & 0x1f02;
                if value & 1 != 0 {
                    self.pending &= !0xe000;
                    self.enable &= !0xe000;
                    self.delay = 0;
                    self.ready = false;
                    self.overtime = false;
                    self.xp &= !2;
                }
            }
            0x5f848..=0x5f84e => self.groups[(a - 0x5f848) >> 1] = value & 1023,
            0x5f860..=0x5f86e => self.palettes[(a - 0x5f860) >> 1] = value & 0xfc,
            0x5f870 => self.clear = value & 3,
            _ => (),
        }
    }

    pub fn irq(&self) -> bool {
        self.pending & self.enable != 0
    }

    pub fn tick(&mut self, t: u32, pixels: &mut [u16]) {
        if self.delay != 0 {
            self.pulse = self.pulse.saturating_sub(QUANTUM);
            self.delay = self.delay.saturating_sub(QUANTUM);
            if self.delay == 0 {
                if self.strip + 1 == STRIPS {
                    self.pending |= XPEND;
                    self.ready = true;
                } else {
                    self.strip += 1;
                    self.begin_strip();
                }
            }
        }
        let visible = self.display & 0x202 == 0x202;
        let busy = 4 << (self.front * 2);
        // FCLK is high for 10 ms. The two five-ms scans are 10 ms apart.
        match t {
            0 => {
                self.status = 0x80;
                if self.display & 2 != 0 {
                    self.pending |= FRAMESTART;
                }
                if self.frames == 0 {
                    self.frames = self.repeat;
                    self.pending |= GAMESTART;
                    if self.delay != 0 {
                        self.pending |= TIMEERR;
                        self.overtime = true;
                    } else {
                        if self.ready {
                            self.front ^= 1;
                            self.ready = false;
                        }
                        if self.xp & 2 != 0 {
                            self.overtime = false;
                            self.strip = 0;
                            self.begin_strip();
                        }
                    }
                } else {
                    self.frames -= 1;
                }
            }
            60000 if visible => self.status |= busy,
            160000 => {
                if visible {
                    self.present(pixels);
                    self.pending |= LFBEND;
                } else {
                    pixels.fill(0);
                }
                self.status &= !busy;
            }
            200000 => self.status = 0,
            260000 if visible => self.status |= busy << 1,
            360000 => {
                if visible {
                    self.pending |= RFBEND;
                }
                self.status = 0;
            }
            _ => (),
        }
    }

    fn present(&self, pixels: &mut [u16]) {
        let [a, b, c, _] = self.brightness;
        let start = self.front * 0x4000;
        for x in 0..WIDTH {
            let group = if self.display & 0x400 != 0 { 0 } else { x / 4 };
            let repeat = 1 + u32::from(self.mem[0x3dc00 / 2 + 0xaf - group] >> 8);
            // Approximate LED duration with a linear ramp and saturation.
            let red =
                [0, a, b, a + b + c].map(|v| ((u32::from(v) * repeat / 2).min(31) as u16) << 11);
            for strip in 0..STRIPS {
                let mut word = self.mem[start + x * 32 + strip];
                for row in 0..8 {
                    pixels[(strip * 8 + row) * WIDTH + x] = red[(word & 3) as usize];
                    word >>= 2;
                }
            }
        }
    }

    fn begin_strip(&mut self) {
        self.pulse = 1120;
        if self.strip == (self.xp >> 8) as usize {
            self.pending |= SBHIT;
        }
        let mut group = 3;
        let mut cost = 2000;
        let mut eyes = [[self.clear * 0x5555; WIDTH]; 2];
        for i in (0..32).rev() {
            let start = WORLDS + i * 16;
            let w = &self.mem[start..start + 16];
            if w[0] & 0x40 != 0 {
                break;
            }
            if w[0] & 0xc000 == 0 {
                cost += 20;
                continue;
            }
            if w[0] & 0x3000 == 0x3000 {
                cost += self.objects(group, &mut eyes);
                group = (group + 3) & 3;
            } else {
                cost += self.background(w, &mut eyes);
            }
        }
        for (eye, line) in eyes.iter().enumerate() {
            let start = eye * 0x8000 + (1 - self.front) * 0x4000 + self.strip;
            for (x, &word) in line.iter().enumerate() {
                self.mem[start + x * 32] = word;
            }
        }
        self.delay = cost;
    }

    fn paint(&self, word: &mut u16, row: usize, cell: u16, x: i32, y: i32, palette: usize) {
        let x = (x as usize & 7) ^ if cell & 0x2000 != 0 { 7 } else { 0 };
        let y = (y as usize & 7) ^ if cell & 0x1000 != 0 { 7 } else { 0 };
        let tile = char_base((cell & 2047) as usize);
        let pen = (self.mem[tile + y] >> (x * 2)) & 3;
        if pen != 0 {
            let color = (self.palettes[palette + (cell >> 14) as usize] >> (pen * 2)) & 3;
            *word = (*word & !(3 << (row * 2))) | (color << (row * 2));
        }
    }

    fn objects(&self, group: usize, eyes: &mut [Strip; 2]) -> u32 {
        let mut index = self.groups[group] as usize;
        let first = if group == 0 {
            0
        } else {
            (self.groups[group - 1] as usize + 1) & 1023
        };
        let mut cost = 28;
        loop {
            let base = OBJECTS + index * 4;
            let obj = &self.mem[base..base + 4];
            let line = self.strip as i32 * 8 - i32::from(obj[2] as u8 as i8);
            let line = ((line + 128) & 255) - 128;
            cost += 1;
            if (-7..=7).contains(&line) {
                cost += 42 + 2 * (8 - line.unsigned_abs());
                for (eye, dest) in eyes.iter_mut().enumerate() {
                    if obj[1] & (0x8000 >> eye) == 0 {
                        continue;
                    }
                    let side = if eye == 0 { -1 } else { 1 };
                    let left = signed(obj[0], 10) + side * signed(obj[1], 10);
                    for i in 0..8 {
                        if let Some(word) = dest.get_mut((left + i) as usize) {
                            for y in line.max(0)..(line + 8).min(8) {
                                self.paint(word, (y - line) as usize, obj[3], i, y, 4);
                            }
                        }
                    }
                }
            }
            if index == first {
                break;
            }
            index = (index + 1023) & 1023;
        }
        cost
    }

    fn background(&self, w: &[u16], eyes: &mut [Strip; 2]) -> u32 {
        let mode = (w[0] >> 12) & 3;
        let map = Background::new(w);
        let top = signed(w[3], 16);
        let strip = self.strip as i32 * 8;
        let from = strip.max(top);
        let mut to = (strip + 8).min(top + signed(w[8], 16) + 1);
        if mode != 2 && top >= strip && top < strip + 8 {
            to = strip + 8;
        }
        let width = 1 + if mode == 2 {
            i32::from(w[7] & 1023)
        } else {
            signed(w[7], 13)
        };
        if from >= to || width <= 0 {
            return 32;
        }
        let dram = |n: usize| self.mem[DRAM + (n & 0xffff)];
        let param = w[9] as usize;
        for (eye, dest) in eyes.iter_mut().enumerate() {
            if w[0] & (0x8000 >> eye) == 0 {
                continue;
            }
            let side = if eye == 0 { -1 } else { 1 };
            let left = signed(w[1], 10) + side * signed(w[2], 10);
            let start = left.max(0);
            let end = (left + width).min(WIDTH as i32);
            if start >= end {
                continue;
            }
            for y in from..to {
                let line = y - top;
                // Keep all source coordinates in 9-bit fractional units.
                let (mx, my, dx, dy, shift) = if mode == 2 {
                    let p = param + line as usize * 8;
                    let a = |field| signed(dram(p + field), 16);
                    (a(0) << 6, a(2) << 6, a(3), a(4), (side * a(1)).max(0))
                } else {
                    let bias = if mode == 1 {
                        signed(dram((param + line as usize * 2) | eye), 13)
                    } else {
                        0
                    };
                    let mx = signed(w[4], 13) + side * signed(w[5], 15) + bias;
                    (mx << 9, (signed(w[6], 13) + line) << 9, 512, 0, 0)
                };
                let delta = start - left + shift;
                let mut sx = mx + dx * delta;
                let mut sy = my + dy * delta;
                for word in &mut dest[start as usize..end as usize] {
                    let (u, v) = (sx >> 9, sy >> 9);
                    let cell = dram(map.cell(u, v));
                    self.paint(word, (y - strip) as usize, cell, u, v, 0);
                    sx += dx;
                    sy += dy;
                }
            }
        }
        // Both eyes run in parallel. Affine worlds fetch one pixel at
        // a time, normal and H-bias worlds fetch whole tile rows.
        let width = width as u32;
        let cost = match mode {
            2 => 80 + 4 * width,
            1 => 98 + 4 * width.div_ceil(8),
            _ => 12 + 18 * width.div_ceil(8) / 8,
        };
        48 + cost * (to - from) as u32
    }
}

struct Background {
    base: usize,
    columns: usize,
    width: usize,
    height: usize,
    outside: Option<usize>,
}

impl Background {
    fn new(w: &[u16]) -> Self {
        let columns = 1 << ((w[0] >> 10) & 3);
        let rows = 1 << ((w[0] >> 8) & 3);
        let count = (columns * rows).min(8);
        Self {
            base: (w[0] as usize & 15) & !(count - 1),
            columns: count / rows,
            width: columns * 512,
            height: rows * 512,
            outside: (w[0] & 0x80 != 0).then_some(w[10] as usize),
        }
    }

    fn cell(&self, u: i32, v: i32) -> usize {
        let (u, v) = (u as usize, v as usize);
        if let Some(idx) = self.outside
            && (u >= self.width || v >= self.height)
        {
            return idx;
        }
        let col = (u >> 9) & (self.columns - 1);
        let row = (v & (self.height - 1)) >> 9;
        let map = self.base + row * self.columns + col;
        map * 4096 + ((v >> 3) & 63) * 64 + ((u >> 3) & 63)
    }
}
