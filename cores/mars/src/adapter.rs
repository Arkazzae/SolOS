//! The shared MARS registers, in SH-2 address order relative to 0x20004000.
use crate::{
    cart::{Cart, SDRAM},
    pwm::Pwm,
    video::Video,
};
use savestate::state;

pub const PWM: u8 = 1;
pub const HINT: u8 = 4;
pub const VINT: u8 = 8;

#[derive(Clone, Copy, PartialEq)]
pub enum Port {
    Md,
    Sh(usize),
}

pub fn lane(addr: u32, byte: u8) -> (u16, u16) {
    if addr & 1 == 0 {
        (u16::from(byte) << 8, 0xff00)
    } else {
        (u16::from(byte), 0x00ff)
    }
}

#[derive(Clone, Default)]
pub struct Dreq {
    pub mode: u16,
    address: [u16; 4],
    left: u16,
    fifo: [u16; 8],
    count: usize,
    ready: usize,
}
state!(Dreq {
    mode,
    address,
    left,
    fifo,
    count,
    ready
});

impl Dreq {
    pub fn readable(&self) -> bool {
        self.ready != 0
    }

    fn push(&mut self, value: u16) {
        if self.mode & 4 == 0 || self.count == self.fifo.len() {
            return;
        }
        self.fifo[self.count] = value;
        self.count += 1;
        // A bank becomes readable only when all four words have arrived.
        if self.count - self.ready == 4 {
            self.ready = self.count;
        }
        self.left = self.left.wrapping_sub(1);
        if self.left == 0 {
            self.mode &= !4;
        }
    }

    fn pop(&mut self) -> u16 {
        if !self.readable() {
            return 0xffff;
        }
        let value = self.fifo[0];
        self.fifo.rotate_left(1);
        self.count -= 1;
        self.ready -= 1;
        value
    }
}

#[derive(Clone)]
pub struct Adapter {
    pub cart: Cart,
    pub sdram: Vec<u8>,
    pub video: Video,
    pub pwm: Pwm,
    pub dreq: Dreq,
    pub control: u16,
    pub bank: u16,
    pub comm: [u16; 8],
    cmd: u16,
    masks: [u8; 2],
    pending: [u8; 2],
    h_reload: u8,
    h_count: u8,
    hen: bool,
}
state!(Adapter {
    cart,
    sdram,
    video,
    pwm,
    dreq,
    control,
    bank,
    comm,
    cmd,
    masks,
    pending,
    h_reload,
    h_count,
    hen
});

impl Adapter {
    pub fn new(cart: Cart) -> Self {
        let mut sdram = vec![0; SDRAM];
        cart.copy_program(&mut sdram);
        let mut comm = [0; 8];
        for (reg, bytes) in comm.iter_mut().zip(b"M_OKS_OK".chunks_exact(2)) {
            *reg = u16::from_be_bytes([bytes[0], bytes[1]]);
        }
        Self {
            cart,
            sdram,
            video: Video::new(),
            pwm: Pwm::default(),
            dreq: Dreq::default(),
            control: 3,
            bank: 0,
            comm,
            cmd: 0,
            masks: [0; 2],
            pending: [0; 2],
            h_reload: 0,
            h_count: 0,
            hen: false,
        }
    }

    pub fn valid(&self) -> bool {
        self.dreq.ready <= self.dreq.count
            && self.dreq.count <= 8
            && self.dreq.count - self.dreq.ready < 4
            && self.pwm.valid()
            && self.bank < 4
            && self.control & !0x8003 == 0
    }

    pub fn owns_video(&self, port: Port) -> bool {
        (self.control & 0x8000 != 0) == (port != Port::Md)
    }

    pub fn signal(&mut self, source: u8) {
        for i in 0..2 {
            self.pending[i] |= self.masks[i] & source;
        }
    }

    pub fn hblank(&mut self) {
        self.video.hblank = true;
        if self.video.vblank && !self.hen {
            self.h_count = self.h_reload;
        } else if self.h_count == 0 {
            self.h_count = self.h_reload;
            self.signal(HINT);
        } else {
            self.h_count -= 1;
        }
    }

    pub fn interrupt(&self, index: usize) -> Option<(u32, u32)> {
        let command = self.cmd & (1 << index) != 0 && self.masks[index] & 2 != 0;
        let level = match self.pending[index] {
            p if p & VINT != 0 => 12,
            p if p & HINT != 0 => 10,
            _ if command => 8,
            p if p & PWM != 0 => 6,
            _ => return None,
        };
        Some((level, 64 + level / 2))
    }

    pub fn read(&mut self, port: Port, reg: u32) -> u16 {
        if reg >= 0x100 && !self.owns_video(port) {
            return 0xffff;
        }
        match (port, reg) {
            (Port::Md, 0) => self.control | 0x80,
            (Port::Md, 2) => self.cmd,
            (Port::Md, 4) => self.bank,
            (Port::Sh(i), 0) => {
                (self.control & 0x8000)
                    | ((self.control & 1) << 9)
                    | (u16::from(self.hen) << 7)
                    | u16::from(self.masks[i])
            }
            (Port::Sh(_), 4) => u16::from(self.h_reload),
            (_, 6) => {
                let full = self.dreq.count == 8;
                let flags = if port == Port::Md {
                    u16::from(full) << 7
                } else {
                    (u16::from(full) << 15) | (u16::from(!self.dreq.readable()) << 14)
                };
                flags | self.dreq.mode
            }
            (_, 8..=14) => self.dreq.address[(reg as usize - 8) / 2],
            (_, 0x10) => self.dreq.left,
            (Port::Sh(_), 0x12) => self.dreq.pop(),
            (_, 0x20..=0x2e) => self.comm[(reg as usize - 0x20) / 2],
            (_, 0x30..=0x38) => self.pwm.read(reg),
            (_, 0x100..=0x10a) => self.video.read(reg - 0x100, self.cart.pal()),
            (_, 0x200..=0x3fe) => self.video.palette[(reg as usize - 0x200) / 2],
            _ => 0,
        }
    }

    pub fn write(&mut self, port: Port, reg: u32, value: u16, mask: u16) {
        if reg >= 0x100 && !self.owns_video(port) {
            return;
        }
        if (0x30..=0x38).contains(&reg) {
            self.pwm.write(reg, value, mask, port != Port::Md);
            return;
        }
        let data = if mask == 0xffff {
            value
        } else if reg == 0x12 || reg >= 0x200 {
            return; // Word-only FIFO and color RAM.
        } else {
            (self.read(port, reg) & !mask) | (value & mask)
        };
        match (port, reg) {
            (Port::Md, 0) => self.control = data & 0x8003,
            (Port::Md, 2) => self.cmd = data & 3,
            (Port::Md, 4) => self.bank = data & 3,
            (Port::Md, 6) => {
                self.dreq.mode = data & 5;
                if data & 4 == 0 {
                    self.dreq.ready = 0;
                    self.dreq.count = 0;
                }
            }
            (Port::Md, 8..=14) => {
                self.dreq.address[(reg as usize - 8) / 2] =
                    if reg == 10 { data & !1 } else { data };
            }
            (Port::Md, 0x10) => self.dreq.left = data & !3,
            (Port::Md, 0x12) => self.dreq.push(data),
            (Port::Sh(i), 0) => {
                self.control = (self.control & 3) | (data & 0x8000);
                self.hen = data & 0x80 != 0;
                self.masks[i] = data as u8 & 15;
            }
            (Port::Sh(_), 4) => self.h_reload = data as u8,
            (Port::Sh(i), 0x16) => self.pending[i] &= !VINT,
            (Port::Sh(i), 0x18) => self.pending[i] &= !HINT,
            (Port::Sh(i), 0x1a) => self.cmd &= !(1 << i),
            (Port::Sh(i), 0x1c) => self.pending[i] &= !PWM,
            (_, 0x20..=0x2e) => self.comm[(reg as usize - 0x20) / 2] = data,
            (_, 0x100..=0x10a) => self.video.write(reg - 0x100, data),
            (_, 0x200..=0x3fe) => self.video.palette[(reg as usize - 0x200) / 2] = data,
            _ => {}
        }
    }
}
