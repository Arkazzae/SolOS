//! Wired GameCube controllers on the Wii serial interface. Support both
//! command/response transfers and automatic polling into the four channels.

use retro::pad;
use savestate::{BadState, State};
use std::cell::Cell;

const POLL: usize = 0x30 / 4;
const CSR: usize = 0x34 / 4;
const STATUS: usize = 0x38 / 4;
const RDST: u32 = 0x2020_2020;

pub struct Serial {
    regs: [u32; 16],
    buffer: [u8; 128],
    modes: [u8; 4],
    // Input is replaced at the start of every frame. Reads acknowledge a
    // channel even when made through the interpreter's shared bus reference.
    pads: [u32; 4],
    acknowledged: Cell<u32>,
}

impl Default for Serial {
    fn default() -> Self {
        Self {
            regs: [0; 16],
            buffer: [0; 128],
            modes: [3; 4],
            pads: [0; 4],
            acknowledged: Cell::new(0),
        }
    }
}

impl State for Serial {
    fn save(&self, out: &mut Vec<u8>) {
        self.regs.save(out);
        self.buffer.save(out);
        self.modes.save(out);
        self.acknowledged.get().save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        self.regs.load(input)?;
        self.buffer.load(input)?;
        self.modes.load(input)?;
        self.acknowledged.get_mut().load(input)?;
        if self.modes.iter().any(|&m| m > 7) || self.acknowledged.get() & !RDST != 0 {
            return Err(BadState);
        }
        Ok(())
    }
}

fn report(p: u32, mode: u8) -> [u8; 8] {
    let pressed = |mask| u8::from(p & mask != 0);
    let direction = |negative, positive| 128 + 96 * pressed(positive) - 96 * pressed(negative);
    let abxy = (p as u8 & 15) | (pressed(pad::START) << 4);
    let l = pressed(pad::L1 | pad::L2);
    let r = pressed(pad::R1 | pad::R2);
    let buttons = 0x80
        | (l << 6)
        | (r << 5)
        | (pressed(pad::SELECT) << 4)
        | (pressed(pad::UP) << 3)
        | (pressed(pad::DOWN) << 2)
        | (pressed(pad::RIGHT) << 1)
        | pressed(pad::LEFT);
    let (a, b) = (255 * pressed(pad::SOUTH), 255 * pressed(pad::EAST));
    let (lt, rt) = (255 * l, 255 * r);
    let nibbles = |x: u8, y: u8| (x & 0xf0) | (y >> 4);
    let [c, d, e, f] = match mode {
        1 => [0x88, lt, rt, nibbles(a, b)],
        2 => [0x88, nibbles(lt, rt), a, b],
        3 => [128, 128, lt, rt],
        4 => [128, 128, a, b],
        _ => [128, 128, nibbles(lt, rt), nibbles(a, b)],
    };
    [
        abxy,
        buttons,
        direction(pad::LEFT, pad::RIGHT),
        direction(pad::DOWN, pad::UP),
        c,
        d,
        e,
        f,
    ]
}

impl Serial {
    pub fn input(&mut self, pads: [u32; 4]) {
        self.pads = pads;
        self.poll();
    }

    fn poll(&mut self) {
        self.regs[STATUS] &= !self.acknowledged.take();
        for channel in 0..4 {
            if self.regs[POLL] & (0x80 >> channel) == 0 {
                continue;
            }
            let at = channel * 3;
            let command = self.regs[at];
            if (command >> 16) & 255 == 0x40 {
                self.modes[channel] = (command >> 8) as u8 & 7;
            }
            let bytes = report(self.pads[channel], self.modes[channel]);
            self.regs[at + 1] = u32::from_be_bytes(bytes[..4].try_into().unwrap());
            self.regs[at + 2] = u32::from_be_bytes(bytes[4..].try_into().unwrap());
            self.regs[STATUS] |= 0x2000_0000 >> (8 * channel);
        }
    }

    fn transfer(&mut self) {
        let control = self.regs[CSR];
        let channel = ((control >> 1) & 3) as usize;
        let size = match (control >> 8) & 127 {
            0 => 128,
            n => n as usize,
        };
        let mut reply = [0; 10];
        let len = match self.buffer[0] {
            0 | 0xff => {
                reply[0] = 9;
                3
            }
            0x40 => {
                self.modes[channel] = self.buffer[1] & 7;
                reply[..8].copy_from_slice(&report(self.pads[channel], self.modes[channel]));
                8
            }
            0x41 | 0x42 => {
                reply[1..6].fill(128);
                10
            }
            _ => 0,
        };
        let n = len.min(size);
        self.buffer[..n].copy_from_slice(&reply[..n]);
        self.regs[CSR] = (control & !0x2000_0001) | 0x8000_0000;
        if size != len {
            self.regs[CSR] |= 1 << 29;
            let flag = if len == 0 {
                8
            } else if size > len {
                1
            } else {
                2
            };
            self.regs[STATUS] |= flag << (24 - channel * 8);
        }
    }

    fn csr(&self) -> u32 {
        let ready = self.regs[STATUS] & !self.acknowledged.get() & RDST != 0;
        self.regs[CSR] | (u32::from(ready) << 28)
    }

    pub fn interrupt(&self) -> bool {
        let csr = self.csr();
        csr & 0xc000_0000 == 0xc000_0000 || csr & 0x1800_0000 == 0x1800_0000
    }

    pub fn read(&self, offset: usize, acknowledge: bool) -> u32 {
        if offset >= 128 {
            return u32::from_be_bytes(self.buffer[offset - 128..offset - 124].try_into().unwrap());
        }
        let i = offset / 4;
        if acknowledge && i < POLL && !i.is_multiple_of(3) {
            self.acknowledged
                .set(self.acknowledged.get() | (0x2000_0000 >> (8 * (i / 3))));
        }
        match i {
            CSR => self.csr(),
            STATUS => self.regs[STATUS] & !self.acknowledged.get(),
            _ => self.regs[i],
        }
    }

    pub fn write(&mut self, offset: usize, value: u32, written: u32) {
        if offset >= 128 {
            self.buffer[offset - 128..offset - 124].copy_from_slice(&value.to_be_bytes());
            return;
        }
        match offset / 4 {
            POLL => {
                self.regs[POLL] = value;
                self.poll();
            }
            CSR => {
                self.regs[CSR] = (self.regs[CSR] & !written & 0xa000_0000) | (value & 0x4fff_ffff);
                if written & 1 != 0 {
                    self.transfer();
                }
            }
            STATUS => {
                self.regs[STATUS] &= !(written & 0x0f0f_0f0f);
                if written & 0x8000_0000 != 0 {
                    self.poll();
                }
            }
            i => self.regs[i] = value,
        }
    }
}
