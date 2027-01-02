//! Serial game pad, countdown timer and wait control.

use retro::pad;
use savestate::state;

#[derive(Clone, Default)]
pub(super) struct Hardware {
    buttons: u16,
    latched: u16,
    input: u16,
    scr: u8,
    serial_bits: u8,
    busy: u32,
    counter: u16,
    reload: u16,
    phase: u32,
    tcr: u8,
    pending: bool,
    wait: u8,
}

const PAD_CYCLES: u32 = 10240; // 16 bits at 31.25 kHz
const FAST: u32 = 400;
const SLOW: u32 = 2000;

state!(Hardware {
    buttons,
    latched,
    input,
    scr,
    serial_bits,
    busy,
    counter,
    reload,
    phase,
    tcr,
    pending,
    wait
});

impl Hardware {
    pub fn new() -> Self {
        Self {
            counter: u16::MAX,
            ..Self::default()
        }
    }

    pub fn valid(&self) -> bool {
        self.serial_bits <= 16
            && self.busy <= PAD_CYCLES
            && self.phase < SLOW
            && self.scr & !0xb1 == 0
            && self.tcr & !0x1b == 0
            && self.wait <= 3
    }

    pub fn set_pad(&mut self, keys: u32) {
        let map = [
            pad::SOUTH,
            pad::EAST,
            pad::R1,
            pad::L1,
            pad::NORTH,
            pad::R2,
            pad::RIGHT,
            pad::LEFT,
            pad::DOWN,
            pad::UP,
            pad::START,
            pad::SELECT,
            pad::WEST,
            pad::L2,
        ];
        self.buttons = 2; // pad signature, normal battery
        for (i, key) in map.into_iter().enumerate() {
            if keys & key != 0 {
                self.buttons |= 4 << i;
            }
        }
    }

    pub fn read(&self, reg: u8) -> u8 {
        match reg & 0x3f {
            4 => 0x9f, // disconnected link
            0x10 => self.input as u8,
            0x14 => (self.input >> 8) as u8,
            0x18 => self.counter as u8,
            0x1c => (self.counter >> 8) as u8,
            0x20 => self.tcr | 0xe4,
            0x24 => self.wait | 0xfc,
            0x28 => self.scr | 0x4c | (u8::from(self.busy != 0) << 1),
            _ => 0,
        }
    }

    pub fn write(&mut self, reg: u8, value: u8) {
        match reg & 0x3f {
            0x18 | 0x1c => {
                if reg & 0x3f == 0x18 {
                    self.reload = (self.reload & 0xff00) | u16::from(value);
                } else {
                    self.reload = (self.reload & 0xff) | (u16::from(value) << 8);
                }
                self.phase = 0;
                self.set_counter(self.reload);
            }
            0x20 => {
                if value & 4 != 0 && (self.counter != 0 || self.tcr & 1 == 0) {
                    self.tcr &= !2;
                    self.pending = false;
                }
                let faster = value & 0x10 != 0 && self.tcr & 0x10 == 0 && self.phase >= FAST;
                self.tcr = (self.tcr & 2) | (value & 0x19);
                if value & 8 == 0 {
                    self.pending = false;
                }
                if self.tcr & 1 != 0 && self.counter == 0 {
                    self.tcr |= 2;
                }
                if faster {
                    self.count();
                }
            }
            0x24 => self.wait = value & 3,
            0x28 => {
                if value & 1 != 0 {
                    self.busy = 0;
                }
                if value & 5 == 4 && self.busy == 0 {
                    self.busy = PAD_CYCLES;
                    self.latched = self.buttons;
                }
                if value & 0x20 != 0 {
                    self.serial_bits = 0;
                    self.latched = self.buttons;
                } else if self.scr & 0x10 != 0 && value & 0x10 == 0 && self.serial_bits < 16 {
                    self.serial_bits += 1;
                    if self.serial_bits == 16 {
                        self.input = self.latched;
                    }
                }
                self.scr = value & 0xb1;
            }
            _ => (),
        }
    }

    fn set_counter(&mut self, value: u16) {
        if value == 0 && self.tcr & 1 != 0 {
            self.tcr |= 2;
            if self.counter != 0 && self.tcr & 8 != 0 {
                self.pending = true;
            }
        }
        self.counter = value;
    }

    fn count(&mut self) {
        if self.tcr & 1 == 0 {
            return;
        }
        if self.counter == 0 {
            self.counter = self.reload;
        }
        if self.counter != 0 {
            self.set_counter(self.counter - 1);
        }
    }

    pub fn tick(&mut self, cycles: u32) {
        if self.busy != 0 {
            self.busy = self.busy.saturating_sub(cycles);
            // A standard pad's signature bit inhibits the key interrupt.
            if self.busy == 0 {
                self.input = self.latched;
            }
        }
        let old = self.phase / FAST;
        self.phase += cycles;
        if self.phase >= SLOW {
            self.phase -= SLOW;
            self.count();
        } else if self.tcr & 0x10 != 0 && self.phase / FAST != old {
            self.count();
        }
    }

    pub fn irq(&self) -> bool {
        self.pending
    }
}
