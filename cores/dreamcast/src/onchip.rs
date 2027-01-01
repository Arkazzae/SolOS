//! The SH7750's on-chip peripherals: the timers (TMU), the interrupt controller (INTC) and the registers of the
//! rest (CCN, BSC, DMAC, CPG, SCIF) that programs write and read back. They live at 0xFF000000 and, mirrored,
//! at 0x1F000000.

use std::collections::HashMap;

/// The CPU clock, 200 MHz; the peripheral clock is a quarter of it.
pub const CPU_HZ: u64 = 200_000_000;

#[derive(Clone, Copy, Default, Debug)]
struct Timer {
    count: u32,
    reload: u32,
    control: u16,
    /// CPU cycles toward the next tick of the counter.
    phase: u64,
}

#[derive(Clone, Debug, Default)]
pub struct OnChip {
    timers: [Timer; 3],
    /// TSTR: which timers run.
    started: u8,
    tocr: u8,
    /// TCPR2: the input capture register.
    capture2: u32,
    /// ICR, IPRA, IPRB, IPRC.
    icr: u16,
    ipr: [u16; 3],
    /// The cycle the timers were last brought up to.
    synced: u64,
    /// Registers nothing here models: written values read back.
    plain: HashMap<u32, u32>,
    /// MMUCR, CCR and the queue address registers, which the machine looks at.
    pub mmucr: u32,
    pub ccr: u32,
    pub qacr: [u32; 2],
    /// TRA, EXPEVT, INTEVT and TEA, as the CPU last set them.
    pub tra: u32,
    pub expevt: u32,
    pub intevt: u32,
    pub tea: u32,
    pub pteh: u32,
    pub ptel: u32,
    pub ttb: u32,
    pub ptea: u32,
}

const TMU: u32 = 0xFFD8_0000;

/// What a register read or write did not model, for the machine's log.
pub enum Hit {
    Modeled,
    Plain,
}

impl OnChip {
    pub fn new() -> OnChip {
        OnChip { ..OnChip::default() }
    }

    /// The prescaler of a timer in CPU cycles per count: the peripheral clock is a quarter of the CPU's, and
    /// TCR's low bits divide it by 4, 16, 64, 256 or 1024 (the RTC clock and the external pin are not run).
    fn divisor(control: u16) -> Option<u64> {
        match control & 7 {
            n @ 0..=4 => Some(4 << (2 * (n + 1))),
            _ => None,
        }
    }

    pub(crate) fn valid_at(&self, cycles: u64) -> bool {
        self.synced <= cycles && cycles - self.synced <= CPU_HZ && self.timers.iter().all(|t| t.phase < 4096)
    }

    /// Brings the running timers up to `now`.
    pub fn sync(&mut self, now: u64) {
        let elapsed = now - self.synced;
        self.synced = now;
        if elapsed == 0 {
            return;
        }
        for (i, t) in self.timers.iter_mut().enumerate() {
            if self.started >> i & 1 == 0 {
                continue;
            }
            let Some(div) = Self::divisor(t.control) else { continue };
            t.phase += elapsed;
            let mut ticks = t.phase / div;
            t.phase %= div;
            while ticks > 0 {
                if ticks <= t.count as u64 {
                    t.count -= ticks as u32;
                    break;
                }
                // The counter passes zero: flag it, and start again from the reload value.
                ticks -= t.count as u64 + 1;
                t.count = t.reload;
                t.control |= 0x100;
                if t.reload == 0 && ticks > 0 {
                    // A zero reload underflows every tick; do not spin on it.
                    ticks = 0;
                }
            }
        }
    }

    /// The timer interrupts waiting: (priority, INTEVT).
    pub fn pending_timers(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.timers.iter().enumerate().filter_map(move |(i, t)| {
            let level = (self.ipr[0] >> (12 - 4 * i)) as u32 & 15;
            (t.control & 0x100 != 0 && t.control & 0x20 != 0).then_some((level, 0x400 + 0x20 * i as u32))
        })
    }

    pub fn read(&mut self, addr: u32, size: u32, now: u64) -> (u32, Hit) {
        let addr = addr | 0xFF00_0000;
        self.sync(now);
        let word = match addr {
            0xFF00_0000 => self.pteh,
            0xFF00_0004 => self.ptel,
            0xFF00_0008 => self.ttb,
            0xFF00_000C => self.tea,
            0xFF00_0010 => self.mmucr,
            0xFF00_001C => self.ccr,
            0xFF00_0020 => self.tra,
            0xFF00_0024 => self.expevt,
            0xFF00_0028 => self.intevt,
            0xFF00_0034 => self.ptea,
            0xFF00_0038 => self.qacr[0],
            0xFF00_003C => self.qacr[1],
            0xFFD0_0000 => self.icr as u32,
            0xFFD0_0004 => self.ipr[0] as u32,
            0xFFD0_0008 => self.ipr[1] as u32,
            0xFFD0_000C => self.ipr[2] as u32,
            0xFFD8_0000 => self.tocr as u32,
            0xFFD8_0004 => self.started as u32,
            0xFFD8_0008 | 0xFFD8_0014 | 0xFFD8_0020 => self.timers[((addr - TMU - 8) / 12) as usize].reload,
            0xFFD8_000C | 0xFFD8_0018 | 0xFFD8_0024 => self.timers[((addr - TMU - 12) / 12) as usize].count,
            0xFFD8_0010 | 0xFFD8_001C | 0xFFD8_0028 => self.timers[((addr - TMU - 16) / 12) as usize].control as u32,
            0xFFD8_002C => self.capture2,
            // The serial port is always ready for another byte, and has nothing to read.
            0xFFE8_0010 => 0x60,
            0xFFE8_001C => 0,
            _ => {
                let at = addr & !3;
                let v = self.plain.get(&at).copied().unwrap_or(0);
                return (extract(v, addr, size), Hit::Plain);
            }
        };
        (extract(word, addr, size), Hit::Modeled)
    }

    pub fn write(&mut self, addr: u32, size: u32, value: u32, now: u64) -> Hit {
        let addr = addr | 0xFF00_0000;
        self.sync(now);
        match addr {
            0xFF00_0000 => self.pteh = value,
            0xFF00_0004 => self.ptel = value,
            0xFF00_0008 => self.ttb = value,
            0xFF00_000C => self.tea = value,
            0xFF00_0010 => self.mmucr = value,
            0xFF00_001C => self.ccr = value,
            0xFF00_0020 => self.tra = value,
            0xFF00_0024 => self.expevt = value,
            0xFF00_0028 => self.intevt = value,
            0xFF00_0034 => self.ptea = value,
            0xFF00_0038 => self.qacr[0] = value,
            0xFF00_003C => self.qacr[1] = value,
            0xFFD0_0000 => self.icr = value as u16,
            0xFFD0_0004 => self.ipr[0] = value as u16,
            0xFFD0_0008 => self.ipr[1] = value as u16,
            0xFFD0_000C => self.ipr[2] = value as u16,
            0xFFD8_0000 => self.tocr = value as u8,
            0xFFD8_0004 => self.started = value as u8 & 7,
            0xFFD8_0008 | 0xFFD8_0014 | 0xFFD8_0020 => self.timers[((addr - TMU - 8) / 12) as usize].reload = value,
            0xFFD8_000C | 0xFFD8_0018 | 0xFFD8_0024 => self.timers[((addr - TMU - 12) / 12) as usize].count = value,
            0xFFD8_0010 | 0xFFD8_001C | 0xFFD8_0028 => {
                let t = &mut self.timers[((addr - TMU - 16) / 12) as usize];
                // The underflow flag can be cleared, not set; the rest is written as is.
                let flag = t.control & 0x100 & value as u16;
                t.control = (value as u16 & 0x13F) & !0x100 | flag;
            }
            0xFFD8_002C => self.capture2 = value,
            _ => {
                let at = addr & !3;
                let old = self.plain.get(&at).copied().unwrap_or(0);
                self.plain.insert(at, merge(old, addr, size, value));
                return Hit::Plain;
            }
        }
        Hit::Modeled
    }
}

/// The part of a 32-bit register that a narrower access at `addr` sees.
pub fn extract(word: u32, addr: u32, size: u32) -> u32 {
    let shift = (addr & 3) * 8;
    match size {
        1 => (word >> shift) & 0xFF,
        2 => (word >> shift) & 0xFFFF,
        _ => word,
    }
}

/// A 32-bit register with a narrower write at `addr` merged in.
pub fn merge(old: u32, addr: u32, size: u32, value: u32) -> u32 {
    let shift = (addr & 3) * 8;
    match size {
        1 => (old & !(0xFF << shift)) | ((value & 0xFF) << shift),
        2 => (old & !(0xFFFF << shift)) | ((value & 0xFFFF) << shift),
        _ => value,
    }
}

savestate::state!(Timer { count, reload, control, phase });

impl savestate::State for OnChip {
    fn save(&self, out: &mut Vec<u8>) {
        self.timers.save(out);
        self.started.save(out);
        self.tocr.save(out);
        self.capture2.save(out);
        self.icr.save(out);
        self.ipr.save(out);
        self.synced.save(out);
        crate::state::save_map(&self.plain, out);
        self.mmucr.save(out);
        self.ccr.save(out);
        self.qacr.save(out);
        self.tra.save(out);
        self.expevt.save(out);
        self.intevt.save(out);
        self.tea.save(out);
        self.pteh.save(out);
        self.ptel.save(out);
        self.ttb.save(out);
        self.ptea.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.timers.load(input)?;
        self.started.load(input)?;
        self.tocr.load(input)?;
        self.capture2.load(input)?;
        self.icr.load(input)?;
        self.ipr.load(input)?;
        self.synced.load(input)?;
        crate::state::load_map(&mut self.plain, input)?;
        self.mmucr.load(input)?;
        self.ccr.load(input)?;
        self.qacr.load(input)?;
        self.tra.load(input)?;
        self.expevt.load(input)?;
        self.intevt.load(input)?;
        self.tea.load(input)?;
        self.pteh.load(input)?;
        self.ptel.load(input)?;
        self.ttb.load(input)?;
        self.ptea.load(input)?;
        Ok(())
    }
}
