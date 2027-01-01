//! Super Game Boy without a system ROM. The handheld runs the game and
//! produces joypad packets and LCD pixels. This implements the display
//! commands described in Pan Docs, using SNES bitplanes and RGB555.
//! With a system ROM the SNES can instead handle the packets itself.
use crate::{HEIGHT, WIDTH, ppu::SPREAD};
use savestate::{State, state, take};

const SCREEN: usize = gb::WIDTH * gb::HEIGHT;
const LEFT: usize = (WIDTH - gb::WIDTH) / 2;
const TOP: usize = (HEIGHT - gb::HEIGHT) / 2;
const MAGIC: &[u8] = b"SOLSGB\x01";

#[derive(Clone)]
pub struct SuperGameBoy {
    handheld: gb::Sgb,
    enabled: bool,
    display: Display,
    pixels: Vec<u16>,
}

#[derive(Clone)]
struct Display {
    command: [u8; 112],
    packets: u8,
    transfer: Option<(u8, u8)>,
    palettes: [[u16; 4]; 4],
    cells: [u8; 360],
    system: Box<[u8; 4096]>,
    attributes: Box<[u8; 4096]>,
    tiles: Box<[u8; 8192]>,
    map: Box<[u8; 4096]>,
    border: bool,
    mask: u8,
    inner: Vec<u16>,
}
state!(Display {
    command,
    packets,
    transfer,
    palettes,
    cells,
    system,
    attributes,
    tiles,
    map,
    border,
    mask,
    inner
});

fn word(data: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([data[at], data[at + 1]])
}

/// Reassemble one row of 20 tiles from the LCD signal, after the game
/// has applied its palette, scrolling, window and sprites.
pub(crate) fn encode_row(pixels: &[u16], bytes: &mut [u8]) {
    for (tile, out) in bytes.chunks_exact_mut(16).enumerate() {
        for y in 0..8 {
            let at = y * gb::WIDTH + tile * 8;
            let (mut lo, mut hi) = (0u8, 0u8);
            for &p in &pixels[at..at + 8] {
                lo = (lo << 1) | p as u8 & 1;
                hi = (hi << 1) | (p >> 1) as u8 & 1;
            }
            out[y * 2] = lo;
            out[y * 2 + 1] = hi;
        }
    }
}

impl SuperGameBoy {
    /// Use the SGB2 CPU initialization and native Game Boy clock.
    pub fn new(rom: &[u8]) -> Result<Self, gb::Error> {
        let handheld = gb::Sgb::new(rom, true)?;
        let mut machine = Self {
            handheld,
            enabled: rom[0x146] == 3 && rom[0x14b] == 0x33,
            display: Display {
                command: [0; 112],
                packets: 0,
                transfer: None,
                palettes: [[0x7fff, 0x56b5, 0x294a, 0]; 4],
                cells: [0; 360],
                system: Box::new([0; 4096]),
                attributes: Box::new([0; 4096]),
                tiles: Box::new([0; 8192]),
                map: Box::new([0; 4096]),
                border: false,
                mask: 0,
                inner: vec![0x7fff; SCREEN],
            },
            pixels: vec![0; WIDTH * HEIGHT],
        };
        machine.display.draw(&mut machine.pixels);
        Ok(machine)
    }

    /// The pads use gb::A, gb::B and the other Game Boy button bits.
    pub fn run_frame(&mut self, pads: [u8; 4]) {
        let d = &mut self.display;
        let previous = d.transfer.take();
        self.handheld.run_frame(
            pads,
            |packet| {
                if self.enabled { d.packet(packet) } else { None }
            },
        );
        let lcd = self.handheld.game().frame();
        let d = &mut self.display;
        // A transfer samples the next complete LCD frame. Software keeps
        // the same picture on the LCD for the whole transfer.
        if let Some((command, dest)) = previous {
            d.capture(command, dest, lcd);
        }
        match d.mask {
            0 => {
                for (i, p) in d.inner.iter_mut().enumerate() {
                    let cell = (i / (gb::WIDTH * 8)) * 20 + i % gb::WIDTH / 8;
                    *p = d.palettes[usize::from(d.cells[cell])][usize::from(lcd[i] & 3)];
                }
            }
            2 => d.inner.fill(0),
            3 => d.inner.fill(d.palettes[0][0]),
            _ => {}
        }
        d.draw(&mut self.pixels);
    }

    pub fn frame(&self) -> &[u16] {
        &self.pixels
    }
    pub fn game(&self) -> &gb::Gb {
        self.handheld.game()
    }
    pub fn pass_time(&mut self, seconds: u64) {
        self.handheld.pass_time(seconds);
    }
    pub fn load_save_data(&mut self, data: &[u8], now: u64) {
        self.handheld.load_save_data(data, now);
    }

    pub fn save_state(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        self.handheld.save(&mut out);
        self.display.save(&mut out);
        out
    }

    pub fn load_state(&mut self, mut bytes: &[u8]) -> Result<(), gb::Error> {
        if take(&mut bytes, MAGIC.len())? != MAGIC {
            return Err(gb::Error::BadState);
        }
        let mut next = self.clone();
        next.handheld.load(&mut bytes)?;
        next.display.load(&mut bytes)?;
        let d = &next.display;
        if !bytes.is_empty()
            || d.packets > 6
            || (d.packets != 0 && d.packets >= d.command[0] & 7)
            || d.mask > 3
            || d.cells.iter().any(|&v| v > 3)
            || d.transfer
                .is_some_and(|(op, _)| !matches!(op, 0x0b | 0x13..=0x15))
        {
            return Err(gb::Error::BadState);
        }
        d.draw(&mut next.pixels);
        *self = next;
        Ok(())
    }
}

impl Display {
    fn packet(&mut self, packet: [u8; 16]) -> Option<u8> {
        let at = usize::from(self.packets) * 16;
        self.command[at..at + 16].copy_from_slice(&packet);
        let count = self.command[0] & 7;
        self.packets += 1;
        if self.packets < count {
            return None;
        }
        self.packets = 0;
        if count == 0 {
            return None;
        }
        let cmd = self.command;
        let data = &cmd[..at + 16];
        let op = cmd[0] >> 3;
        let arg = cmd[1];
        match op {
            0..=3 => {
                let (first, second) = [(0, 1), (2, 3), (0, 3), (1, 2)][usize::from(op)];
                for i in 1..4 {
                    self.palettes[first][i] = word(data, 1 + 2 * i) & 0x7fff;
                    self.palettes[second][i] = word(data, 7 + 2 * i) & 0x7fff;
                }
                self.backdrop(word(data, 1) & 0x7fff);
            }
            4 => {
                for rect in data[2..].chunks_exact(6).take(usize::from(arg)) {
                    self.rectangle(rect);
                }
            }
            5 => {
                for &line in data[2..].iter().take(usize::from(arg)) {
                    for (n, cell) in self.cells.iter_mut().enumerate() {
                        let pos = if line & 0x80 != 0 { n / 20 } else { n % 20 };
                        if pos == usize::from(line & 31) {
                            *cell = (line >> 5) & 3;
                        }
                    }
                }
            }
            6 => {
                for (n, cell) in self.cells.iter_mut().enumerate() {
                    let pos = if arg & 64 != 0 { n / 20 } else { n % 20 };
                    let cut = usize::from(cmd[2]);
                    let shift = if pos < cut {
                        2
                    } else if pos == cut {
                        4
                    } else {
                        0
                    };
                    *cell = (arg >> shift) & 3;
                }
            }
            7 => {
                let vertical = cmd[5] & 1 != 0;
                let x = usize::from(arg).min(19);
                let y = usize::from(cmd[2]).min(17);
                let start = if vertical { x * 18 + y } else { y * 20 + x };
                let len = usize::from(word(data, 3))
                    .min(360)
                    .min((data.len() - 6) * 4);
                for i in 0..len {
                    let pos = (start + i) % 360;
                    let dest = if vertical {
                        pos % 18 * 20 + pos / 18
                    } else {
                        pos
                    };
                    self.cells[dest] = unpack(&data[6..], i);
                }
            }
            0x0a => {
                for (n, pal) in self.palettes.iter_mut().enumerate() {
                    let base = usize::from(word(data, 1 + 2 * n) & 511) * 8;
                    for (i, c) in pal.iter_mut().enumerate() {
                        *c = word(&self.system[..], base + i * 2) & 0x7fff;
                    }
                }
                self.backdrop(self.palettes[0][0]);
                if cmd[9] & 0x80 != 0 {
                    self.attribute_file(cmd[9]);
                }
                if cmd[9] & 0x40 != 0 {
                    self.mask = 0;
                }
            }
            0x11 => return Some(arg & 3),
            0x0b | 0x13..=0x15 => self.transfer = Some((op, arg)),
            0x16 => self.attribute_file(arg),
            0x17 => self.mask = arg & 3,
            _ => {}
        }
        None
    }

    fn backdrop(&mut self, color: u16) {
        for pal in &mut self.palettes {
            pal[0] = color;
        }
    }

    fn rectangle(&mut self, r: &[u8]) {
        let flags = r[0] & 7;
        for (i, cell) in self.cells.iter_mut().enumerate() {
            let (x, y) = ((i % 20) as u8, (i / 20) as u8);
            let area = if x < r[2] || x > r[4] || y < r[3] || y > r[5] {
                2
            } else if x > r[2] && x < r[4] && y > r[3] && y < r[5] {
                0
            } else {
                match flags {
                    1 => 0,
                    4 => 2,
                    _ => 1,
                }
            };
            if flags & (1 << area) != 0 {
                *cell = (r[1] >> (area * 2)) & 3;
            }
        }
    }

    fn attribute_file(&mut self, selection: u8) {
        let file = usize::from(selection & 63);
        if file < 45 {
            for (i, cell) in self.cells.iter_mut().enumerate() {
                *cell = unpack(&self.attributes[file * 90..], i);
            }
        }
        if selection & 64 != 0 {
            self.mask = 0;
        }
    }

    fn capture(&mut self, op: u8, dest: u8, lcd: &[u16]) {
        let block: &mut [u8] = match op {
            0x0b => &mut self.system[..],
            0x13 if dest & 2 == 0 => {
                let at = usize::from(dest & 1) * 4096;
                &mut self.tiles[at..at + 4096]
            }
            0x14 => {
                self.border = true;
                &mut self.map[..]
            }
            0x15 => &mut self.attributes[..],
            _ => return,
        };
        for (dst, src) in block.chunks_mut(320).zip(lcd.chunks_exact(gb::WIDTH * 8)) {
            encode_row(src, dst);
        }
    }

    fn draw(&self, out: &mut [u16]) {
        if !self.border {
            out.fill(0);
        }
        for (y, line) in out.chunks_exact_mut(WIDTH).enumerate() {
            let inside = (TOP..TOP + gb::HEIGHT).contains(&y);
            if inside {
                let from = (y - TOP) * gb::WIDTH;
                line[LEFT..LEFT + gb::WIDTH].copy_from_slice(&self.inner[from..from + gb::WIDTH]);
            }
            if !self.border {
                continue;
            }
            for (x, cell) in line.chunks_exact_mut(8).enumerate() {
                let attr = word(&self.map[..], (y / 8 * 32 + x) * 2);
                let overlay = inside && (LEFT / 8..LEFT / 8 + 20).contains(&x);
                if overlay && attr & 0x2000 == 0 {
                    continue;
                }
                let row = if attr & 0x8000 != 0 { 7 - y % 8 } else { y % 8 };
                let start = usize::from(attr & 255) * 32 + row * 2;
                let spread = |offset: usize| SPREAD[usize::from(self.tiles[start + offset])];
                let lanes = spread(0) | (spread(1) << 1) | (spread(16) << 2) | (spread(17) << 3);
                let pal = 0x800 + usize::from((attr >> 10) & 3) * 32;
                for (i, pixel) in cell.iter_mut().enumerate() {
                    let n = if attr & 0x4000 == 0 { i } else { 7 - i };
                    let c = (lanes >> (8 * n)) as usize & 15;
                    if c != 0 {
                        *pixel = word(&self.map[..], pal + 2 * c) & 0x7fff;
                    } else if !overlay {
                        *pixel = self.palettes[0][0];
                    }
                }
            }
        }
    }
}

fn unpack(data: &[u8], i: usize) -> u8 {
    (data[i / 4] >> (6 - 2 * (i % 4))) & 3
}

#[cfg(test)]
#[path = "sgb_tests.rs"]
mod tests;
