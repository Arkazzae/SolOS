//! The CPU waiting in a loop that polls WRAM, as games wait for NMI: a load
//! (`LDA` or `BIT`, direct or absolute), then a branch back to it. Once a turn
//! measured between two of the bus's events left the registers as they were,
//! the following turns are the same turn again until something could write
//! WRAM or interrupt the CPU (`Bus::quiet_until`): the clock moves on past
//! them at once, through the events that fall there.

use crate::{bus::Bus, cpu};

#[derive(Clone, Copy)]
pub(crate) struct Wait {
    /// The load's and the branch's addresses (NONE: no loop known).
    head: u32,
    branch: u32,
    /// Instructions since the head, and the registers, clock and the next
    /// event's clock there.
    steps: u32,
    seen: cpu::Registers,
    at: u64,
    event: Option<u64>,
    /// A PC found not to be in such a loop.
    rejected: u32,
}

const NONE: u32 = u32::MAX;

impl Wait {
    pub(crate) fn new() -> Wait {
        Wait { head: NONE, branch: NONE, steps: 0, seen: cpu::Cpu::new().r, at: 0, event: None, rejected: NONE }
    }

    /// Before the CPU's step: the clocks of whole turns to pass, when the
    /// loop's head is reached again with no event since it was left.
    #[inline]
    pub(crate) fn before_step(&mut self, cpu: &cpu::Cpu, bus: &Bus) -> u32 {
        let pc = u32::from(cpu.r.pbr) << 16 | u32::from(cpu.r.pc);
        self.steps = self.steps.wrapping_add(1);
        if pc == self.head {
            self.visit(cpu, bus)
        } else {
            // Waiting loops run for thousands of steps: look now and then.
            if self.steps & 255 == 0 && pc != self.branch && pc != self.rejected {
                self.find(pc, cpu, bus);
            }
            0
        }
    }

    #[inline(never)]
    fn visit(&mut self, cpu: &cpu::Cpu, bus: &Bus) -> u32 {
        let quiet = bus.quiet_until();
        let event = quiet.map(|(event, _)| event);
        let mut skip = 0;
        if let Some((_, end)) = quiet
            && self.steps == 3
            && self.event == event
            && self.seen == cpu.r
            && !cpu.waiting
            && !cpu.stopped
            && Self::loop_branch(bus, self.head, &cpu.r) == Some(self.branch)
        {
            let period = bus.clocks - self.at;
            let turns = (end - bus.clocks - 1) / period;
            skip = (turns * period).min(u64::from(u32::MAX) / 2 / period * period) as u32;
        }
        // After a skip the next turn may take clocks from an event.
        let event = if skip != 0 { None } else { event };
        (self.seen, self.at, self.event, self.steps) = (cpu.r, bus.clocks + u64::from(skip), event, 1);
        skip
    }

    /// The branch's address if a WRAM polling loop starts at `head`.
    fn loop_branch(bus: &Bus, head: u32, r: &cpu::Registers) -> Option<u32> {
        let byte = |offset: u32| bus.peek(head & 0xff0000 | (head + offset) & 0xffff);
        let (length, address) = match byte(0) {
            0xa5 | 0x24 => (2, u32::from(r.d.wrapping_add(u16::from(byte(1))))),
            0xad | 0x2c => (3, u32::from(r.dbr) << 16 | u32::from(byte(1)) | u32::from(byte(2)) << 8),
            _ => return None,
        };
        let back = (-(length as i8 + 2)) as u8;
        let next = if byte(0) & 8 == 0 { address & 0xff0000 | (address + 1) & 0xffff } else { (address + 1) & 0xffffff };
        (matches!(byte(length), 0x10 | 0x30 | 0x50 | 0x70 | 0xd0 | 0xf0)
            && byte(length + 1) == back
            && Bus::is_wram(address)
            && Bus::is_wram(next))
        .then_some(head & 0xff0000 | (head + length) & 0xffff)
    }

    /// A PC in a polling loop: its load or its branch.
    #[inline(never)]
    fn find(&mut self, pc: u32, cpu: &cpu::Cpu, bus: &Bus) {
        for back in [0u32, 2, 3] {
            let head = pc & 0xff0000 | pc.wrapping_sub(back) & 0xffff;
            if let Some(branch) = Self::loop_branch(bus, head, &cpu.r)
                && (back == 0 || branch == pc)
            {
                (self.head, self.branch, self.event) = (head, branch, None);
                return;
            }
        }
        self.rejected = pc;
    }
}
