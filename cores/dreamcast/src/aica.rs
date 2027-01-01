//! The AICA's control side: its 32 KB of registers, the ARM7 that runs the sound driver out of the 2 MB of sound
//! RAM, and the interrupts and timers between the ARM and the SH-4. The channels, DSP and mixer are not here yet:
//! their registers read back what is written.
//!
//! The SH-4 sees the registers at 0x00700000 and the sound RAM at 0x00800000; the ARM sees the RAM at 0 and the
//! registers at 0x00800000. The ARM is held in reset by bit 0 of the register at 0x2C00 and runs at 22.58 MHz,
//! 512 cycles to a sample of the 44.1 kHz sound clock.

use crate::arm7::{Arm7, ArmBus};
use crate::sgc::Sgc;

pub const REGS: usize = 0x8000;
/// SH-4 cycles to a sample (200 MHz / 44.1 kHz).
pub const SAMPLE_CYCLES: u64 = 4535;
/// ARM cycles to a sample.
const ARM_CYCLES: i32 = 512;

const ARMRST: usize = 0x2C00;
const TIMERS: usize = 0x2890;
const SCIEB: usize = 0x289C;
const SCIPD: usize = 0x28A0;
const SCIRE: usize = 0x28A4;
const SCILV: usize = 0x28A8;
const MCIEB: usize = 0x28B4;
const MCIPD: usize = 0x28B8;
const MCIRE: usize = 0x28BC;
const REG_L: usize = 0x2D00;
const REG_M: usize = 0x2D04;

/// Interrupt bits, common to the ARM's and the SH-4's set.
pub const INT_SCPU: u16 = 1 << 5;
pub const INT_TIMER_A: u16 = 1 << 6;
pub const INT_SAMPLE_DONE: u16 = 1 << 10;

#[derive(Clone, Copy, Debug, Default)]
struct Timer {
    /// Samples to the next count, and samples left to it.
    step: u32,
    left: u32,
}

/// Everything but the ARM, which the ARM's bus borrows while it runs.
pub struct State {
    pub regs: Vec<u8>,
    enabled: bool,
    timers: [Timer; 3],
    /// The interrupt line into the ARM, and the level register it will read when it takes it.
    line: bool,
    level: u32,
    /// The ARM wrote the accept register.
    accepted: bool,
    pub samples: u64,
    /// Registers the ARM wrote, and where (debugging).
    pub arm_writes: u64,
    pub arm_write_hist: std::collections::BTreeMap<u32, u32>,
    pub arm_read_hist: std::collections::BTreeMap<u32, u32>,
    /// A write to the reset register: true to hold the ARM, false to let it go.
    reset_request: Option<bool>,
    /// The voices, and the mixed output not yet taken: interleaved left and right samples.
    pub sgc: Sgc,
    pub audio: Vec<i16>,
}

pub struct Aica {
    pub arm: Arm7,
    pub s: State,
}

struct Bus<'a> {
    s: &'a mut State,
    ram: &'a mut [u8],
}

impl ArmBus for Bus<'_> {
    fn read8(&mut self, a: u32) -> u8 {
        if a >= 0x0080_0000 {
            let r = (a as usize) & (REGS - 1);
            *self.s.arm_read_hist.entry(r as u32 & !1).or_default() += 1;
            if r == REG_L {
                return self.s.level as u8;
            }
            return self.s.regs[r];
        }
        self.ram[a as usize & (self.ram.len() - 1)]
    }
    fn read16(&mut self, a: u32) -> u16 {
        u16::from_le_bytes([self.read8(a & !1), self.read8(a | 1)])
    }
    fn read32(&mut self, a: u32) -> u32 {
        if a >= 0x0080_0000 {
            // Registers are 16 bits wide: a word read gets one.
            let r = (a as usize) & (REGS - 1) & !3;
            if r == REG_L {
                return self.s.level;
            }
            return get16(&self.s.regs, r) as u32;
        }
        let at = a as usize & (self.ram.len() - 1) & !3;
        u32::from_le_bytes(self.ram[at..at + 4].try_into().unwrap())
    }
    fn write8(&mut self, a: u32, v: u8) {
        if a >= 0x0080_0000 {
            self.s.arm_writes += 1;
            let r = (a as usize) & (REGS - 1);
            *self.s.arm_write_hist.entry(r as u32 & !1).or_default() += 1;
            if r == REG_M {
                if v & 1 != 0 {
                    self.s.accepted = true;
                }
                return;
            }
            self.s.write(r, 1, v as u32);
            return;
        }
        let at = a as usize & (self.ram.len() - 1);
        self.ram[at] = v;
    }
    fn write16(&mut self, a: u32, v: u16) {
        if a >= 0x0080_0000 {
            self.s.arm_writes += 1;
            let r = (a as usize) & (REGS - 1) & !1;
            *self.s.arm_write_hist.entry(r as u32).or_default() += 1;
            if r == REG_M {
                if v & 1 != 0 {
                    self.s.accepted = true;
                }
                return;
            }
            self.s.write(r, 2, v as u32);
            return;
        }
        self.write8(a & !1, v as u8);
        self.write8(a | 1, (v >> 8) as u8);
    }
    fn write32(&mut self, a: u32, v: u32) {
        if a >= 0x0080_0000 {
            self.write16(a & !3, v as u16);
            return;
        }
        let at = a as usize & (self.ram.len() - 1) & !3;
        self.ram[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
}

impl Default for Aica {
    fn default() -> Self {
        Aica::new()
    }
}

fn get16(regs: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([regs[at], regs[at + 1]])
}

fn set16(regs: &mut [u8], at: usize, v: u16) {
    regs[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

impl State {
    fn retime(&mut self, timer: usize) {
        let md = (get16(&self.regs, TIMERS + 4 * timer) >> 8) & 7;
        let step = 1u32 << md;
        if self.timers[timer].step != step {
            self.timers[timer] = Timer { step, left: step };
        }
    }

    /// The level (0-7) the interrupt number's bit maps to, from SCILV0-2.
    fn level_of(&self, int: u32) -> u32 {
        let bit = 1u8 << int.min(7);
        (self.regs[SCILV] & bit != 0) as u32
            | ((self.regs[SCILV + 4] & bit != 0) as u32) << 1
            | ((self.regs[SCILV + 8] & bit != 0) as u32) << 2
    }

    /// The ARM's interrupt input rises when something enabled is pending, with the level of the first such bit
    /// (a lower bit has the higher priority); it stays up until the ARM accepts it.
    fn update_arm_interrupts(&mut self) {
        let p = get16(&self.regs, SCIEB) & get16(&self.regs, SCIPD) & 0x7FF;
        if p != 0 && !self.line {
            self.line = true;
            self.level = self.level_of(p.trailing_zeros());
        }
    }

    /// A write to a register, from either CPU: the interrupt, timer and reset registers do something.
    fn write(&mut self, at: usize, size: u32, value: u32) {
        let at = at & (REGS - 1);
        let (at, size, value) = if size == 4 { (at & !3, 2, value & 0xFFFF) } else { (at, size, value) };
        let store = |regs: &mut Vec<u8>, at: usize| {
            regs[at] = value as u8;
            if size == 2 && at + 1 < REGS {
                regs[at + 1] = (value >> 8) as u8;
            }
        };
        match at {
            ARMRST => {
                store(&mut self.regs, at);
                self.reset_request = Some(value & 1 != 0);
            }
            SCIEB => {
                set16(&mut self.regs, SCIEB, value as u16 & 0x7FF);
                self.update_arm_interrupts();
            }
            SCIPD => {
                // Only the CPU-to-CPU bit can be set by a write.
                if value & INT_SCPU as u32 != 0 {
                    let v = get16(&self.regs, SCIPD) | INT_SCPU;
                    set16(&mut self.regs, SCIPD, v);
                    self.update_arm_interrupts();
                }
            }
            SCIRE => {
                let v = get16(&self.regs, SCIPD) & !(value as u16);
                set16(&mut self.regs, SCIPD, v);
                self.update_arm_interrupts();
            }
            MCIEB => set16(&mut self.regs, MCIEB, value as u16 & 0x7FF),
            MCIPD => {
                if value & INT_SCPU as u32 != 0 {
                    let v = get16(&self.regs, MCIPD) | INT_SCPU;
                    set16(&mut self.regs, MCIPD, v);
                }
            }
            MCIRE => {
                let v = get16(&self.regs, MCIPD) & !(value as u16);
                set16(&mut self.regs, MCIPD, v);
            }
            a if (TIMERS..TIMERS + 12).contains(&a) && a % 4 == 0 => {
                store(&mut self.regs, a);
                self.retime((a - TIMERS) / 4);
            }
            _ => {
                store(&mut self.regs, at);
                // A write that sets KYONEX (bit 15 of a channel's first register) keys the channels on and off.
                if at < 0x2000 && at % 0x80 <= 1 && self.regs[at - at % 0x80 + 1] & 0x80 != 0 {
                    self.sgc.key_ex(&mut self.regs);
                }
            }
        }
    }

    fn raise(&mut self, bits: u16) {
        for at in [SCIPD, MCIPD] {
            let v = get16(&self.regs, at) | bits;
            set16(&mut self.regs, at, v);
        }
    }
}

impl Aica {
    pub(crate) fn valid_timers(&self) -> bool {
        self.s.timers.iter().all(|t| t.step.is_power_of_two() && t.step <= 128 && (1..=t.step).contains(&t.left))
    }

    pub fn new() -> Aica {
        let mut regs = vec![0u8; REGS];
        regs[ARMRST] = 1; // the ARM starts held in reset
        let mut s = State { regs, enabled: false, timers: [Timer::default(); 3], line: false, level: 0, accepted: false, samples: 0, arm_writes: 0, arm_write_hist: Default::default(), arm_read_hist: Default::default(), reset_request: None, sgc: Sgc::new(), audio: Vec::new() };
        for i in 0..3 {
            s.retime(i);
        }
        Aica { arm: Arm7::new(), s }
    }

    pub fn arm_running(&self) -> bool {
        self.s.enabled
    }

    /// Whether the SH-4 has an interrupt from the AICA waiting.
    pub fn sh4_pending(&self) -> bool {
        get16(&self.s.regs, MCIEB) & get16(&self.s.regs, MCIPD) & 0x7FF != 0
    }

    pub fn read(&mut self, offset: u32, size: u32) -> u32 {
        let at = offset as usize & (REGS - 1);
        match size {
            1 => self.s.regs[at] as u32,
            2 => get16(&self.s.regs, at & !1) as u32,
            // A word read of a 16-bit register gets that register.
            _ => get16(&self.s.regs, at & !3) as u32,
        }
    }

    /// A write from the SH-4.
    pub fn write(&mut self, offset: u32, size: u32, value: u32) {
        self.s.write(offset as usize, size, value);
        if let Some(held) = self.s.reset_request.take() {
            if held {
                // Held in reset: the ARM is back at the start when it is let go.
                self.arm.reset();
                self.s.enabled = false;
                self.s.line = false;
            } else {
                self.s.enabled = true;
            }
        }
        self.arm.fiq_line = self.s.line;
    }

    /// One sample of the sound clock: the timers count, the interrupts are looked at, and the ARM runs.
    pub fn sample(&mut self, ram: &mut [u8]) {
        let s = &mut self.s;
        s.samples += 1;
        for i in 0..3 {
            let t = &mut s.timers[i];
            t.left -= 1;
            if t.left == 0 {
                t.left = t.step;
                let at = TIMERS + 4 * i;
                s.regs[at] = s.regs[at].wrapping_add(1);
                if s.regs[at] == 0 {
                    s.raise(INT_TIMER_A << i);
                }
            }
        }
        s.raise(INT_SAMPLE_DONE);
        let (l, r) = s.sgc.mix(&s.regs, ram);
        if s.audio.len() < 44100 * 2 * 4 {
            s.audio.push(l.clamp(-32768, 32767) as i16);
            s.audio.push(r.clamp(-32768, 32767) as i16);
        }
        s.update_arm_interrupts();
        self.arm.fiq_line = s.line;
        if !s.enabled {
            return;
        }
        let mut budget = ARM_CYCLES;
        while budget > 0 {
            let mut bus = Bus { s: &mut self.s, ram: &mut *ram };
            budget -= self.arm.step(&mut bus) as i32;
            if self.s.accepted {
                // The ARM wrote the accept register: the line drops, and rises again for what is still pending.
                self.s.accepted = false;
                self.s.line = false;
                self.s.update_arm_interrupts();
            }
            self.arm.fiq_line = self.s.line;
        }
    }
}

savestate::state!(Timer { step, left });

savestate::state!(Aica { arm, s });

savestate::state!(State {
    regs, enabled, timers, line, level, accepted, samples, arm_writes, reset_request, sgc,
});
