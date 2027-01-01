//! SETA ST010 and ST011. Both are µPD96050s with different programs and
//! clocks. The S-CPU can address their battery-backed data RAM directly.
//! See fullsnes (DSP-n/ST010/ST011) and the SHVC-1DS0B-20 board map.
//!
//! Without the ST010 image, run the eight racing commands at the write
//! to $21. The register layout comes from the Super Famicom development
//! wiki (ST010). Arithmetic and side effects were checked with synthetic
//! LoROM probes against the Snes9x chip as a black box. The shogi program
//! needs its own 52 KiB image.

use crate::Error;
use crate::upd7725::Upd96050;
use savestate::{BadState, State};

#[derive(Clone)]
pub(crate) struct Seta {
    dsp: Option<Upd96050>,
}

impl State for Seta {
    fn save(&self, out: &mut Vec<u8>) {
        self.dsp.is_some().save(out);
        if let Some(dsp) = &self.dsp {
            dsp.save(out);
        }
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut firmware = false;
        firmware.load(input)?;
        if firmware != self.dsp.is_some() {
            return Err(BadState);
        }
        if let Some(dsp) = &mut self.dsp {
            dsp.load(input)?;
        }
        Ok(())
    }
}

enum Port {
    Data,
    Status,
    Ram(usize),
}

fn port(addr: u32) -> Option<Port> {
    match addr & 0x78_0000 {
        0x60_0000 if addr & 0xc000 == 0 => Some(if addr & 1 == 0 { Port::Data } else { Port::Status }),
        0x68_0000 if addr & 0x8000 == 0 => Some(Port::Ram(addr as usize & 0xfff)),
        _ => None,
    }
}

impl Seta {
    pub fn new(st011: bool, pal: bool, firmware: Option<&[u8]>) -> Result<Self, Error> {
        let dsp = match firmware {
            Some(image) => {
                let hz = if st011 { 15_000_000 } else { 11_000_000 };
                Some(Upd96050::from_image(image, pal, hz).ok_or(Error::BadFirmware)?)
            }
            None if st011 => return Err(Error::MissingFirmware("st011")),
            None => None,
        };
        Ok(Self { dsp })
    }

    pub fn valid_state(&self) -> bool {
        self.dsp.as_ref().is_none_or(Upd96050::valid_state)
    }

    pub fn run_until(&mut self, clocks: u64, ram: &mut [u8]) {
        if let Some(dsp) = &mut self.dsp {
            dsp.run_until(clocks, ram);
        }
    }

    pub fn read(&self, addr: u32, ram: &[u8]) -> Option<u8> {
        Some(match port(addr)? {
            Port::Data => self.dsp.as_ref().map_or(0, Upd96050::peek_data),
            Port::Status => self.dsp.as_ref().map_or(0x84, Upd96050::read_status),
            Port::Ram(i) => ram[i],
        })
    }

    pub fn read_cpu(&mut self, addr: u32, ram: &mut [u8], clocks: u64) -> Option<u8> {
        let p = port(addr)?;
        self.run_until(clocks, ram);
        Some(match p {
            Port::Data => self.dsp.as_mut().map_or(0, Upd96050::read_data),
            Port::Status => self.dsp.as_ref().map_or(0x84, Upd96050::read_status),
            Port::Ram(i) => ram[i],
        })
    }

    pub fn write(&mut self, addr: u32, value: u8, ram: &mut [u8], clocks: u64) {
        let Some(p) = port(addr) else { return };
        self.run_until(clocks, ram);
        match p {
            Port::Data => {
                if let Some(dsp) = &mut self.dsp {
                    dsp.write_data(value);
                }
            }
            Port::Status => {}
            Port::Ram(i) => {
                ram[i] = value;
                if self.dsp.is_none() && i == 0x21 && value & 0x80 != 0 {
                    command(ram);
                    ram[0x20] = 0;
                    ram[0x21] &= 0x7f;
                }
            }
        }
    }
}

fn word(ram: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([ram[at], ram[at + 1]])
}

fn store(ram: &mut [u8], at: usize, n: u16) {
    ram[at..at + 2].copy_from_slice(&n.to_le_bytes());
}

fn store_long(ram: &mut [u8], at: usize, n: i32) {
    ram[at..at + 4].copy_from_slice(&n.to_le_bytes());
}

// Angles use a full turn of 65536. Only the high byte addresses the
// sine table. The measured samples differ from a rounded sine by one
// in these sixteen positions.
fn sine(angle: u16) -> i32 {
    let i = angle >> 8;
    let radians = f64::from(i) * std::f64::consts::TAU / 256.0;
    let correction = match i {
        120 | 131 | 147 | 163 => -1,
        206 | 227 | 231 | 234 | 238 | 239 | 241 | 244 | 246 | 248 | 252 | 254 => 1,
        _ => 0,
    };
    (32767.0 * radians.sin()).round() as i32 + correction
}

// Reduce to the chip's 32 x 32 first-quadrant table. A nonzero
// component never disappears when the larger one is scaled down.
fn direction(x: i16, y: i16) -> (u16, u16, u16, u16) {
    let mut a = x.unsigned_abs();
    let mut b = y.unsigned_abs();
    let quadrant = match (x < 0, y < 0) {
        (false, false) => 0,
        (false, true) => 0x4000,
        (true, true) => 0x8000,
        (true, false) => 0xc000,
    };
    if quadrant & 0x4000 != 0 && x != 0 {
        std::mem::swap(&mut a, &mut b);
    }
    while a.max(b) > 31 {
        a = if a > 1 { a >> 1 } else { a };
        b = if b > 1 { b >> 1 } else { b };
    }
    let angle = match (a, b) {
        (10, 9) => 32,
        (31, 8) => 53,
        _ => (f64::from(a).atan2(f64::from(b)) * 256.0 / std::f64::consts::TAU).round() as u16,
    };
    let heading = if x == 0 && y < 0 { 0 } else { ((128 + angle) << 8) ^ quadrant };
    (a, b, quadrant, heading)
}

fn command(ram: &mut [u8]) {
    let x = word(ram, 0) as i16;
    let y = word(ram, 2) as i16;
    let theta = word(ram, 4);
    match ram[0x20] {
        1 => {
            let (a, b, quadrant, heading) = direction(x, y);
            store(ram, 0, a);
            store(ram, 2, b);
            store(ram, 4, quadrant);
            store(ram, 6, y as u16);
            store(ram, 0x10, heading);
        }
        2 => {
            // Stable descending sort of the scores with their driver IDs.
            let count = usize::from(word(ram, 0x24).min(32));
            for i in 1..count {
                let mut j = i * 2;
                while j != 0 && word(ram, 0x40 + j) > word(ram, 0x40 + j - 2) {
                    for at in [0x40, 0x80] {
                        ram.swap(at + j, at + j - 2);
                        ram.swap(at + j + 1, at + j - 1);
                    }
                    j -= 2;
                }
            }
        }
        3 | 6 => {
            // The product is doubled, including the wrap at -32768 squared.
            let mul = |a: i16, b: i16| (i32::from(a) * i32::from(b)) << 1;
            if ram[0x20] == 3 {
                store_long(ram, 0x10, mul(x, theta as i16));
                store_long(ram, 0x14, mul(y, theta as i16));
            } else {
                store_long(ram, 0x10, mul(x, y));
            }
        }
        4 => {
            // Order the magnitudes unsigned, then use signed words for
            // the two Q15 products, including a magnitude of 8000h.
            let (a, b) = (x.unsigned_abs(), y.unsigned_abs());
            let major = i32::from(a.max(b) as i16);
            let minor = i32::from(a.min(b) as i16);
            let distance = (major * 31472 + minor * 13036 + 16384) >> 15;
            store(ram, 0x10, distance as u16);
        }
        5 => drive(ram),
        7 => {
            let sin = sine(x as u16);
            let cos = sine((x as u16).wrapping_add(0x4000));
            for i in 0..176 {
                // A perspective scale of 896 at the top, halving in 8.8 lines.
                let scale = (39424 + (44 + 5 * i) / 2) / (44 + 5 * i);
                let a = ((cos * scale) >> 15) as u16;
                let b = ((sin * scale) >> 15) as u16;
                let at = i as usize * 2;
                store(ram, 0xf0 + at, a);
                store(ram, 0x250 + at, b);
                store(ram, 0x3b0 + at, if b == 0 { 0 } else { !b });
                store(ram, 0x510 + at, a);
            }
            store(ram, 0, (x as u16) >> 8);
        }
        8 => {
            let sin = sine(theta);
            let cos = sine(theta.wrapping_add(0x4000));
            let x = i32::from(x);
            let y = i32::from(y);
            store(ram, 0x10, (((x * cos) >> 15) + ((y * sin) >> 15)) as u16);
            store(ram, 0x12, (((y * cos) >> 15) - ((x * sin) >> 15)) as u16);
        }
        _ => {}
    }
}

// One step of the simulated driver's steering and acceleration. Positions
// are 16.16, speed is 8.8, and a waypoint is a narrow gate on one axis.
fn drive(ram: &mut [u8]) {
    let dx = word(ram, 0xc0).wrapping_sub(word(ram, 0xc6)) as i16;
    let dy = word(ram, 0xc2).wrapping_sub(word(ram, 0xca)) as i16;
    let mut angle = word(ram, 0xcc);
    let delta = direction(dx, dy).3.wrapping_sub(angle) as i16;
    let turn = delta.unsigned_abs();
    let speed = word(ram, 0xd4);
    let speed = match turn {
        0x8000 => 0,
        0x1000.. => speed.saturating_sub(turn >> 4),
        _ => speed.saturating_add(word(ram, 0xd6)).min(word(ram, 0xd8)),
    };
    if delta >> 8 != 0 {
        angle = if delta < 0 { angle.wrapping_sub(0x280) } else { angle.wrapping_add(0x280) };
    }
    store(ram, 0xcc, angle);
    store(ram, 0xce, delta as u16);
    store(ram, 0xd0, dx as u16);
    store(ram, 0xd2, dy as u16);
    store(ram, 0xd4, speed);
    let (narrow, wide) = if word(ram, 0xda) & 0x8000 != 0 { (dx, dy) } else { (dy, dx) };
    if narrow.unsigned_abs() < 8 && wide.unsigned_abs() < 128 {
        let next_x = word(ram, 0xde);
        let next_y = word(ram, 0xe0);
        store(ram, 0xc0, next_x);
        store(ram, 0xc2, next_y & 0xfff);
        store(ram, 0xda, ((next_y as i16) >> 15) as u16);
        ram[0xdc] |= 8;
    }
    for (at, direction) in [(0xc4, angle), (0xc8, angle.wrapping_add(0x4000))] {
        let pos = i32::from_le_bytes(ram[at..at + 4].try_into().unwrap());
        let offset = (sine(direction) >> 5) * i32::from(speed >> 8) * 2;
        store_long(ram, at, pos.wrapping_sub(offset) & 0x1fff_ffff);
    }
}

#[cfg(test)]
#[path = "seta_tests.rs"]
mod tests;
