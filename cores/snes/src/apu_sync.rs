//! Synchronise CPUIO at bus accesses, including S-SMP reads halfway through
//! the access (ares/sfc/smp/memory.cpp). Registers are committed when the
//! instruction ends. If interrupted, decode it again from the same registers,
//! replaying only the return values of already completed bus operations.
//! No RAM snapshot and no repeated effects on timers, ports or the DSP.
use super::{Apu, Bus, spc};
use savestate::{BadState, State, state};

const MAX_CYCLES: usize = 12; // DIV YA,X
const LONGEST: u64 = MAX_CYCLES as u64 * 10; // slowest TEST divider

#[derive(Clone, Copy, Default)]
pub(super) struct Prefix {
    values: [u8; MAX_CYCLES],
    done: u8,
    spent: u8,     // whole clocks elapsed in the current bus access
    sampled: bool, // CPUIO read already latched into values[done]
}
state!(Prefix {
    values,
    done,
    spent,
    sampled
});

impl Prefix {
    pub(super) fn active(&self) -> bool {
        self.done != 0 || self.spent != 0 || self.sampled
    }
}

impl Apu {
    /// Time in half SPC700 clocks. Only the CPUIO input latch needs the
    /// extra bit. Timers, external write edges and DSP steps use whole clocks.
    pub fn sync(&mut self, halves: u64) {
        let target = halves / 2;
        if target < self.bus.clocks {
            // A snapshot from the instruction-granular scheduler may be ahead.
            return;
        }
        self.bus.set_dsp_due();
        let fast_end = target.saturating_sub(LONGEST - 1);
        if self.bus.clocks < fast_end {
            if self.prefix.active() {
                let finished = self.step_with_budget(2 * LONGEST as u32);
                debug_assert!(finished);
            }
            // No budget checks in the ordinary SPC700 dispatch loop.
            while self.bus.clocks < fast_end {
                self.cpu.step(&mut self.bus);
            }
        }
        while self.bus.clocks * 2 < halves {
            let budget = (halves - self.bus.clocks * 2) as u32;
            if !self.step_with_budget(budget) {
                break;
            }
        }
        self.bus.catch_up();
    }

    pub(super) fn finish_instruction(&mut self) {
        self.bus.set_dsp_due();
        let finished = self.step_with_budget(2 * LONGEST as u32);
        debug_assert!(finished);
        self.bus.catch_up();
    }

    fn step_with_budget(&mut self, halves: u32) -> bool {
        let mut cpu = self.cpu.clone();
        let mut slice = Slice {
            bus: &mut self.bus,
            prefix: &mut self.prefix,
            cursor: 0,
            halves,
            stopped: false,
            valid: false,
        };
        cpu.step(&mut slice);
        if slice.stopped {
            return false;
        }
        self.cpu = cpu;
        self.prefix = Prefix::default();
        true
    }

    pub fn save_prefix(&self, out: &mut Vec<u8>) {
        if self.prefix.active() {
            savestate::put_record(out, "spc700", &self.prefix);
        }
    }

    pub fn clear_prefix(&mut self) {
        self.prefix = Prefix::default();
    }

    pub fn load_prefix(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        if self.prefix.active() {
            return Err(BadState);
        }
        self.prefix.load(input)?;
        if !self.prefix.active() || usize::from(self.prefix.done) >= MAX_CYCLES {
            return Err(BadState);
        }
        // Decode the prefix without advancing time. This must reach a valid
        // unfinished access, not an already completed instruction.
        let mut check = Slice {
            bus: &mut self.bus,
            prefix: &mut self.prefix,
            cursor: 0,
            halves: 0,
            stopped: false,
            valid: false,
        };
        self.cpu.clone().step(&mut check);
        if !check.valid {
            return Err(BadState);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Access {
    Read(u16),
    Write(u16, u8, bool),
    Idle,
}

impl Access {
    fn cycles(self, bus: &Bus) -> u32 {
        match self {
            Self::Read(addr) | Self::Write(addr, ..) => bus.access_cycles(addr),
            Self::Idle => bus.access_cycles(0xf0),
        }
    }

    fn port(self) -> Option<usize> {
        match self {
            Self::Read(addr @ 0xf4..=0xf7) => Some(usize::from(addr - 0xf4)),
            _ => None,
        }
    }
}

struct Slice<'a> {
    bus: &'a mut Bus,
    prefix: &'a mut Prefix,
    cursor: u8,
    halves: u32,
    stopped: bool,
    valid: bool,
}

impl Slice<'_> {
    fn access(&mut self, op: Access) -> u8 {
        if self.stopped {
            return 0;
        }
        let i = usize::from(self.cursor);
        self.cursor += 1;
        if i < usize::from(self.prefix.done) {
            return self.prefix.values[i];
        }
        let cycles = op.cycles(self.bus);
        let spent = u32::from(self.prefix.spent);
        if self.halves == 0 {
            self.stopped = true;
            self.valid = spent < cycles
                && if self.prefix.sampled {
                    op.port().is_some() && 2 * spent + 1 >= cycles
                } else {
                    op.port().is_none() || 2 * spent < cycles
                };
            return 0;
        }
        let end = 2 * spent + self.halves;
        if let Some(port) = op.port()
            && !self.prefix.sampled
            && end >= cycles
        {
            self.prefix.values[i] = self.bus.input[port];
            self.prefix.sampled = true;
        }
        let elapsed = (end / 2).min(cycles);
        if elapsed != spent {
            self.bus.wait(spent, elapsed);
        }
        if elapsed < cycles {
            self.prefix.spent = elapsed as u8;
            self.stopped = true;
            return 0;
        }
        self.halves = end - 2 * cycles;
        let value = match op {
            Access::Read(_) if self.prefix.sampled => self.prefix.values[i],
            Access::Read(addr) => self.bus.finish_read(addr),
            Access::Write(addr, value, page_one) => {
                self.bus.finish_write(addr, value, page_one);
                0
            }
            Access::Idle => 0,
        };
        self.prefix.values[i] = value;
        self.prefix.done += 1;
        self.prefix.spent = 0;
        self.prefix.sampled = false;
        value
    }
}

impl spc::Bus for Slice<'_> {
    fn read(&mut self, addr: u16) -> u8 {
        self.access(Access::Read(addr))
    }
    fn write(&mut self, addr: u16, value: u8, page_one: bool) {
        self.access(Access::Write(addr, value, page_one));
    }
    fn idle(&mut self) {
        self.access(Access::Idle);
    }
}

#[cfg(test)]
#[path = "apu_sync_tests.rs"]
mod tests;
