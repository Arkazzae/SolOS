//! Seta ST018 in Hayazashi Nidan Morita Shogi 2. Run the ARM program from
//! the cartridge's separate st018.rom dump, including the shogi engine.
//!
//! The CPU ports are described in fullsnes. The ROM layout, ARM-side
//! handshake and oscillator are documented in snes-st-python's
//! OPEN-QUESTIONS.md. The mirrors, unmapped reads, timer and reset delay
//! follow the ares ARMDSP model. Timings are approximate.

use savestate::state;

#[path = "st018_arm.rs"]
mod arm;
use arm::Arm;

const PROGRAM: usize = 0x20000;
const DATA: usize = 0x8000;
const RAM: usize = 0x4000;
const FREQUENCY: u64 = 21_440_000;
const STARTUP: u32 = 65_536;

#[derive(Clone, Default)]
struct Bridge {
    to_arm: Option<u8>,
    to_snes: Option<u8>,
    signal: bool,
    reset: bool,
    startup: u32,
    timer: u32,
    reload: u32,
}

state!(Bridge {
    to_arm,
    to_snes,
    signal,
    reset,
    startup,
    timer,
    reload
});

impl Bridge {
    fn status(&self) -> u8 {
        u8::from(self.to_snes.is_some())
            | (u8::from(self.signal) << 2)
            | (u8::from(self.to_arm.is_some()) << 3)
            | (u8::from(self.startup == 0) << 7)
    }

    fn arm_write(&mut self, addr: u32, byte: u8) {
        match addr & 63 {
            0 => self.to_snes = Some(byte),
            0x10 => self.signal = true,
            0x20 | 0x24 | 0x28 => {
                let shift = (addr & 12) * 2;
                self.reload = (self.reload & !(255 << shift)) | (u32::from(byte) << shift);
            }
            0x2c => self.timer = self.reload,
            _ => {}
        }
    }
}

#[derive(Clone)]
struct Memory {
    firmware: Box<[u8]>,
    ram: Box<[u8; RAM]>,
    bridge: Bridge,
    // Any memory side effect since the last candidate wait loop.
    changed: bool,
}

state!(Memory { ram, bridge });

impl Memory {
    fn read(&mut self, addr: u32, byte: bool, fetch: u32) -> u32 {
        let (data, pos): (&[u8], usize) = match addr >> 29 {
            0 => (&self.firmware, addr as usize & (PROGRAM - 1)),
            2 => {
                return match addr & 63 {
                    0x10 => {
                        self.changed |= self.bridge.to_arm.is_some();
                        u32::from(self.bridge.to_arm.take().unwrap_or(0))
                    }
                    0x20 => u32::from(self.bridge.status()),
                    _ => 0,
                };
            }
            3 => return if byte { 1 } else { 0x4040_4001 },
            5 => (&self.firmware, PROGRAM + (addr as usize & (DATA - 1))),
            7 => (&self.ram[..], addr as usize & (RAM - 1)),
            _ => return if byte { fetch & 255 } else { fetch },
        };
        if byte {
            u32::from(data[pos])
        } else {
            let at = pos & !3;
            u32::from_le_bytes(data[at..at + 4].try_into().unwrap())
        }
    }

    fn write(&mut self, addr: u32, byte: bool, data: u32) {
        self.changed = true;
        match addr >> 29 {
            2 => self.bridge.arm_write(addr, data as u8),
            7 => {
                let pos = addr as usize & (RAM - 1);
                if byte {
                    self.ram[pos] = data as u8;
                } else {
                    let at = pos & !3;
                    self.ram[at..at + 4].copy_from_slice(&data.to_le_bytes());
                }
            }
            _ => {}
        }
    }
}

#[derive(Clone)]
pub(crate) struct St018 {
    arm: Arm,
    memory: Memory,
    master_hz: u64,
    clocks: u64,
    fraction: u64,
    // Cycles still owed by a completed instruction on the next slice.
    debt: u32,
}

state!(St018 {
    arm,
    memory,
    clocks,
    fraction,
    debt
});

impl St018 {
    pub fn new(firmware: &[u8], pal: bool) -> Option<Self> {
        if firmware.len() != PROGRAM + DATA {
            return None;
        }
        Some(Self {
            arm: Arm::reset(),
            memory: Memory {
                firmware: firmware.into(),
                ram: Box::new([0; RAM]),
                bridge: Bridge {
                    startup: STARTUP,
                    ..Bridge::default()
                },
                changed: false,
            },
            master_hz: if pal { 21_281_370 } else { 21_477_272 },
            clocks: 0,
            fraction: 0,
            debt: 0,
        })
    }

    pub fn valid_state(&self) -> bool {
        let b = &self.memory.bridge;
        self.arm.valid_state()
            && self.fraction < self.master_hz
            && self.debt < 20
            && b.startup <= STARTUP
            && (!b.reset || b.startup == STARTUP)
            && (b.startup == 0 || self.debt == 0)
            && b.timer < 1 << 24
            && b.reload < 1 << 24
    }

    pub fn read(&self, addr: u32) -> Option<u8> {
        if addr & 0x40ff00 != 0x3800 {
            return None;
        }
        let b = &self.memory.bridge;
        Some(match addr & 6 {
            0 => b.to_snes.unwrap_or(0),
            4 => b.status(),
            _ => 0,
        })
    }

    pub fn read_cpu(&mut self, addr: u32) -> Option<u8> {
        let byte = self.read(addr)?;
        match addr & 6 {
            0 => self.memory.bridge.to_snes = None,
            2 => self.memory.bridge.signal = false,
            _ => {}
        }
        Some(byte)
    }

    pub fn write(&mut self, addr: u32, value: u8) {
        if addr & 0x40ff00 != 0x3800 {
            return;
        }
        let b = &mut self.memory.bridge;
        match addr & 6 {
            2 => b.to_arm = Some(value),
            4 if !b.reset && value & 1 != 0 => {
                self.arm = Arm::reset();
                self.debt = 0;
                *b = Bridge {
                    reset: true,
                    startup: STARTUP,
                    ..Bridge::default()
                };
            }
            4 => b.reset = value & 1 != 0,
            _ => {}
        }
    }

    pub fn run_until(&mut self, target: u64) {
        if target <= self.clocks {
            return;
        }
        let elapsed = target - self.clocks;
        self.clocks = target;
        let part = elapsed % self.master_hz * FREQUENCY + self.fraction;
        self.fraction = part % self.master_hz;
        let mut budget = (elapsed / self.master_hz)
            .saturating_mul(FREQUENCY)
            .saturating_add(part / self.master_hz);
        let b = &mut self.memory.bridge;
        if b.reset {
            return;
        }
        let startup = budget.min(u64::from(b.startup));
        b.startup -= startup as u32;
        budget -= startup;
        if budget <= u64::from(self.debt) {
            self.debt -= budget as u32;
            return;
        }
        budget -= u64::from(self.debt);
        self.debt = 0;

        // A taken backward branch with the exact same ARM state and no
        // memory changes can repeat until the next console access. Only
        // the timer changes autonomously, and it has no readable port.
        let mut previous: Option<(Arm, u64)> = None;
        while budget > 0 {
            let pc = self.arm.pc();
            let cycles = self.arm.step(&mut self.memory);
            let timer = &mut self.memory.bridge.timer;
            *timer = timer.saturating_sub(cycles);
            if u64::from(cycles) >= budget {
                self.debt = cycles - budget as u32;
                break;
            }
            budget -= u64::from(cycles);
            if budget > 128 && self.arm.pc() <= pc {
                if let Some((arm, before)) = &previous
                    && !self.memory.changed
                    && self.arm == *arm
                {
                    let left = budget % (before - budget);
                    *timer = u64::from(*timer).saturating_sub(budget - left) as u32;
                    budget = left;
                    previous = None;
                } else {
                    previous = Some((self.arm.clone(), budget));
                }
                self.memory.changed = false;
            }
        }
    }
}

#[cfg(test)]
#[path = "st018_tests.rs"]
mod tests;
