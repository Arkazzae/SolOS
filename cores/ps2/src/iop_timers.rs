//! Six physical IOP counters, advanced by elapsed EE clocks and video edges.
//!
//! Independent implementation from PS2SDK timrman.c/h, ps2tek's IOP Timers,
//! and PCSX2 IopCounters.cpp (facts only; no translated emulator source).
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/timrman/src/timrman.c>
//! <https://psi-rockin.github.io/ps2tek/>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/IopCounters.cpp>
//!
//! Functional IRQ profile, not a claim of capture-exact obscure MODE behavior:
//! mode writes reset count/divider/flags and arm IRQ; low-half mode reads
//! snapshot then clear flags and rearm. A non-toggle target write rearms.
//! One-shot disables until rearm; repeated pulse rearms on the next source
//! tick; repeated toggle emits on alternating eligible events. Target zero
//! matches on wrap, never just from a register write. Simultaneous target-zero
//! and overflow coalesce into one IRQ transition. Byte strobes use the same
//! low-half MODE acknowledgement; unused high lanes read zero. Pending-mode
//! IRQ latches and pulse duration on silicon remain outside capture validation.
//! Ordinary PADMAN RTC3 mode0x15a, target>0 is fully functional.

pub const BASES: [u32; 6] = [
    0x1f80_1100,
    0x1f80_1110,
    0x1f80_1120,
    0x1f80_1480,
    0x1f80_1490,
    0x1f80_14a0,
];
pub const IRQS: [u8; 6] = [4, 5, 6, 14, 15, 16];
pub const WIDTHS: [u8; 6] = [16, 16, 16, 32, 32, 32];
const WRITABLE_MODE: u16 = 0x63ff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingProfile {
    Functional,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub count: u32,
    pub target: u32,
    pub mode: u16,
    pub phase: u64,
    pub waiting_for_gate: bool,
    pub irq_events: u64,
    pub profile: TimingProfile,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Counter {
    count: u32,
    target: u32,
    control: u16,
    flags: u16,
    armed: bool,
    phase: u64,
    waiting_for_gate: bool,
    irq_events: u64,
}
impl Default for Counter {
    fn default() -> Self {
        Self {
            count: 0,
            target: 0,
            control: 0,
            flags: 0,
            armed: true,
            phase: 0,
            waiting_for_gate: false,
            irq_events: 0,
        }
    }
}
impl Counter {
    fn mode(&self) -> u16 {
        self.control | self.flags | (u16::from(self.armed) << 10)
    }
    fn clear_count(&mut self) {
        self.count = 0;
        self.phase = 0;
    }
    fn increments(&mut self, ticks: u64, bits: u8) -> bool {
        if ticks == 0 {
            return false;
        }
        let limit = 1u64 << bits;
        let current = u64::from(self.count);
        let target = u64::from(self.target);
        let distance = if target > current {
            target - current
        } else {
            limit - current + target
        };
        if ticks < distance.min(limit - current) {
            self.count += ticks as u32;
            if self.control & 0xc0 == 0x40 {
                self.armed = true;
            }
            return false;
        }
        let (matches, overflows, last_match, last_overflow);
        if self.control & 8 != 0 && target != 0 && ticks >= distance {
            let rest = ticks - distance;
            matches = 1 + rest / target;
            overflows = u64::from(current + distance >= limit);
            self.count = (rest % target) as u32;
            last_match = rest.is_multiple_of(target);
            last_overflow = false;
        } else {
            (self.count, overflows) = match current.checked_add(ticks) {
                Some(sum) => ((sum % limit) as u32, sum / limit),
                None => {
                    let sum = u128::from(current) + u128::from(ticks);
                    (
                        (sum % u128::from(limit)) as u32,
                        (sum / u128::from(limit)) as u64,
                    )
                }
            };
            matches = if ticks >= distance {
                1 + (ticks - distance) / limit
            } else {
                0
            };
            last_match = matches != 0 && (ticks - distance).is_multiple_of(limit);
            last_overflow = overflows != 0 && self.count == 0;
        }
        if matches != 0 {
            self.flags |= 1 << 11;
        }
        if overflows != 0 {
            self.flags |= 1 << 12;
        }
        let compare_irq = self.control & 0x10 != 0;
        let overflow_irq = self.control & 0x20 != 0;
        let mut events =
            if compare_irq { matches } else { 0 } + if overflow_irq { overflows } else { 0 };
        if target == 0 && compare_irq && overflow_irq {
            events -= matches; // Same clock edge, one physical IRQ output.
        }
        let repeat = self.control & 0x40 != 0;
        let toggle = self.control & 0x80 != 0;
        let raised = if repeat && !toggle {
            // A pulse is rearmed by every subsequent source tick, even if no
            // register or IRQ flag was read between compare events.
            self.armed = !(compare_irq && last_match || overflow_irq && last_overflow);
            events
        } else if repeat {
            let raised = events / 2 + u64::from(self.armed && events & 1 != 0);
            if events & 1 != 0 {
                self.armed = !self.armed;
            }
            raised
        } else if self.armed && events != 0 {
            self.armed = false;
            1
        } else {
            0
        };
        self.irq_events = self.irq_events.saturating_add(raised);
        raised != 0
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct IopTimers {
    counters: [Counter; 6],
    horizontal_blank: bool,
    vertical_blank: bool,
}
fn decode(address: u32) -> Option<(usize, u32)> {
    BASES.iter().enumerate().find_map(|(index, &base)| {
        (base..base + 12)
            .contains(&address)
            .then(|| (index, address - base))
    })
}
impl IopTimers {
    pub fn snapshot(&self, index: usize) -> Option<Snapshot> {
        let counter = self.counters.get(index)?;
        Some(Snapshot {
            count: counter.count,
            target: counter.target,
            mode: counter.mode(),
            phase: counter.phase,
            waiting_for_gate: counter.waiting_for_gate,
            irq_events: counter.irq_events,
            profile: TimingProfile::Functional,
        })
    }
    /// Establish physical input levels after IOP reset, without manufacturing
    /// an edge, line pulse, gate reset, or interrupt.
    pub fn synchronize_blank_levels(&mut self, horizontal: bool, vertical: bool) {
        self.horizontal_blank = horizontal;
        self.vertical_blank = vertical;
    }
    fn running(&self, index: usize) -> bool {
        let c = self.counters[index];
        if c.control & 1 == 0 {
            return true;
        }
        let mode = (c.control >> 1) & 3;
        if matches!(index, 2 | 4 | 5) {
            return mode & 1 != 0;
        }
        let blank = if index == 0 {
            self.horizontal_blank
        } else {
            self.vertical_blank
        };
        match mode {
            0 => !blank,
            1 => true,
            2 => !c.waiting_for_gate && blank,
            _ => !c.waiting_for_gate,
        }
    }
    fn rate(&self, index: usize) -> Option<(u64, u64)> {
        let control = self.counters[index].control;
        if matches!(index, 1 | 3) && control & 0x100 != 0 {
            return None;
        }
        if index == 0 && control & 0x100 != 0 {
            return Some((375, 8192));
        }
        let divisor = match index {
            2 if control & 0x200 != 0 => 8,
            4 | 5 => [1, 8, 16, 256][((control >> 13) & 3) as usize],
            _ => 1,
        };
        Some((1, divisor * 8))
    }
    /// Conservative deadline of the next counter match/wrap in EE cycles.
    /// This may be a status-only boundary with IRQ masked, never a promise of
    /// an interrupt. HBLANK/gate changes remain the video scheduler's events.
    pub fn next_event_ee(&self) -> Option<u64> {
        (0..6)
            .filter_map(|index| {
                if !self.running(index) {
                    return None;
                }
                let (numerator, denominator) = self.rate(index)?;
                let c = self.counters[index];
                let wrap = (1u64 << WIDTHS[index]) - u64::from(c.count);
                let target = if c.target > c.count {
                    u64::from(c.target - c.count)
                } else {
                    wrap + u64::from(c.target)
                };
                // At most 2^32 increments with a denominator of at most 8192.
                let units = wrap.min(target) * denominator - c.phase;
                Some(if numerator == 1 { units } else { units.div_ceil(numerator) })
            })
            .min()
    }
    pub fn advance_ee(&mut self, ee_cycles: u64) -> u32 {
        if ee_cycles == 0 {
            return 0;
        }
        let mut interrupts = 0;
        for index in 0..6 {
            if !self.running(index) {
                self.counters[index].phase = 0;
                continue;
            }
            let Some((numerator, denominator)) = self.rate(index) else {
                continue;
            };
            let c = &mut self.counters[index];
            // All dividers are powers of two. Only an explicit long
            // advance can overflow the narrow accumulator.
            let shift = denominator.trailing_zeros();
            let increments = if let Some(units) = ee_cycles
                .checked_mul(numerator)
                .and_then(|v| v.checked_add(c.phase))
            {
                c.phase = units & (denominator - 1);
                units >> shift
            } else {
                let units = u128::from(ee_cycles) * u128::from(numerator) + u128::from(c.phase);
                c.phase = units as u64 & (denominator - 1);
                (units >> shift) as u64
            };
            if c.increments(increments, WIDTHS[index]) {
                interrupts |= 1 << IRQS[index];
            }
        }
        interrupts
    }
    /// A changed high horizontal level contributes one line pulse. VBLANK
    /// start/end also latch the real independent INTC IRQ0/11 outputs.
    pub fn blank(&mut self, vertical: bool, high: bool) -> u32 {
        let old = if vertical {
            self.vertical_blank
        } else {
            self.horizontal_blank
        };
        if old == high {
            return 0;
        }
        let mut interrupts = if vertical {
            1 << if high { 0 } else { 11 }
        } else {
            0
        };
        if !vertical && high {
            for index in [1, 3] {
                if self.running(index)
                    && self.counters[index].control & 0x100 != 0
                    && self.counters[index].increments(1, WIDTHS[index])
                {
                    interrupts |= 1 << IRQS[index];
                }
            }
        }
        for index in if vertical {
            &[1usize, 3][..]
        } else {
            &[0usize][..]
        } {
            let c = &mut self.counters[*index];
            if c.control & 1 == 0 {
                continue;
            }
            match (c.control >> 1) & 3 {
                1 if !high => c.clear_count(),
                2 => {
                    c.clear_count();
                    if high {
                        c.waiting_for_gate = false;
                    }
                }
                3 if !high && c.waiting_for_gate => {
                    c.waiting_for_gate = false;
                    c.phase = 0;
                }
                _ => {}
            }
        }
        if vertical {
            self.vertical_blank = high;
        } else {
            self.horizontal_blank = high;
        }
        interrupts
    }
    pub fn read(&mut self, address: u32, width: u8) -> Option<u32> {
        if !matches!(width, 1 | 2 | 4) || address & (u32::from(width) - 1) != 0 {
            return None;
        }
        let (index, offset) = decode(address)?;
        let c = &mut self.counters[index];
        let value = match offset & !3 {
            0 => c.count,
            4 => {
                let value = u32::from(c.mode());
                if offset & 3 < 2 {
                    c.flags = 0;
                    c.armed = true;
                }
                value
            }
            8 => c.target,
            _ => return None,
        };
        Some(
            (value >> ((offset & 3) * 8))
                & if width == 4 {
                    u32::MAX
                } else {
                    (1 << (width * 8)) - 1
                },
        )
    }
    /// Aligned word address and bitmask, without an implicit side-effecting read.
    pub fn write_masked(&mut self, address: u32, value: u32, mask: u32) -> bool {
        if address & 3 != 0 {
            return false;
        }
        let Some((index, offset)) = decode(address) else {
            return false;
        };
        if mask == 0 {
            return true;
        }
        let c = &mut self.counters[index];
        let width_mask = if WIDTHS[index] == 16 {
            0xffff
        } else {
            u32::MAX
        };
        match offset {
            0 => c.count = (c.count & !mask | value & mask) & width_mask,
            4 => {
                if mask & 0xffff != 0 {
                    let mask = mask as u16 & WRITABLE_MODE;
                    c.control = (c.control & !mask) | (value as u16 & mask);
                    c.clear_count();
                    c.flags = 0;
                    c.armed = true;
                    c.waiting_for_gate = c.control & 1 != 0
                        && matches!(index, 0 | 1 | 3)
                        && (c.control >> 1) & 3 >= 2;
                }
            }
            8 => {
                c.target = (c.target & !mask | value & mask) & width_mask;
                if c.control & 0x80 == 0 {
                    c.armed = true;
                }
            }
            _ => return false,
        }
        true
    }
}
