//! 6532 I/O and timer. Timer and PA7 flags are polled on the 6507.

use crate::{RESET, SELECT};
use savestate::state;

#[derive(Clone, Default)]
pub(super) struct Riot {
    port: [u8; 2],
    direction: [u8; 2],
    timer: u8,
    divider: u16,
    remaining: u16,
    expired: bool,
    just_expired: bool,
    rising_edge: bool,
    pa7: bool,
    edge: bool,
}

state!(Riot { port, direction, timer, divider, remaining, expired, just_expired, rising_edge, pa7, edge });

impl Riot {
    pub fn valid(&self) -> bool {
        matches!(self.divider, 0 | 1 | 8 | 64 | 1024) && self.remaining <= self.divider
    }

    pub fn tick(&mut self) {
        self.just_expired = false;
        if self.remaining == 0 {
            return;
        }
        self.remaining -= 1;
        if self.remaining == 0 {
            self.timer = self.timer.wrapping_sub(1);
            if self.timer == 0xff {
                self.expired = true;
                self.just_expired = true;
            }
            self.remaining = if self.expired { 1 } else { self.divider };
        }
    }

    fn lines(&self, port: usize, pads: [u16; 2]) -> u8 {
        let pins = if port == 0 {
            // Left joystick on the high nibble, right on the low nibble.
            !((pads[0] as u8) << 4 | (pads[1] as u8 & 15))
        } else {
            // Color enabled and both difficulty switches in position B.
            let switches = pads[0] | pads[1];
            0x3f ^ u8::from(switches & RESET != 0) ^ (u8::from(switches & SELECT != 0) << 1)
        };
        let outputs = self.direction[port];
        (self.port[port] & outputs) | (pins & !outputs)
    }

    pub fn update_pins(&mut self, pads: [u16; 2]) {
        let high = self.lines(0, pads) & 0x80 != 0;
        self.edge |= high != self.pa7 && high == self.rising_edge;
        self.pa7 = high;
    }

    pub fn read(&mut self, reg: u8, pads: [u16; 2]) -> u8 {
        match reg {
            0 | 2 => self.lines(usize::from(reg >> 1), pads),
            1 | 3 => self.direction[usize::from(reg >> 1)],
            4 | 6 => {
                if self.expired && !self.just_expired {
                    self.expired = false;
                    self.remaining = self.divider;
                }
                self.timer
            }
            _ => {
                let flags = (u8::from(self.expired) << 7) | (u8::from(self.edge) << 6);
                self.edge = false;
                flags
            }
        }
    }

    pub fn write(&mut self, reg: u8, data: u8) {
        if reg & 4 == 0 {
            let port = usize::from((reg >> 1) & 1);
            if reg & 1 == 0 {
                self.port[port] = data;
            } else {
                self.direction[port] = data;
            }
        } else if reg & 0x10 != 0 {
            self.timer = data;
            self.divider = [1, 8, 64, 1024][usize::from(reg & 3)];
            // The first decrement follows the load by one machine cycle.
            self.remaining = 1;
            self.expired = false;
            self.just_expired = false;
        } else {
            self.rising_edge = reg & 1 != 0;
            self.edge = false;
        }
    }
}
