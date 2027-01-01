//! EE counters, interrupt controller and DMA register bank. Timers accept EE
//! clock ticks; the current interpreter supplies instruction ticks, not timed
//! dual-issue execution. Device completion must come from an actual transfer.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Timer {
    pub count: u16,
    pub mode: u16,
    pub compare: u16,
    pub hold: u16,
    phase: u64,
    gate_high: bool,
    gate_started: bool,
}

impl Timer {
    /// Counting (CUE), with its compare or overflow interrupt enabled: it
    /// will raise its INTC line with time, whatever its gate does now.
    pub fn interrupt_enabled(&self) -> bool {
        self.mode & 0x80 != 0 && self.mode & 0x300 != 0
    }
    fn running(&self) -> bool {
        if self.mode & 0x80 == 0 {
            return false;
        }
        if self.mode & 4 == 0 {
            return true;
        }
        if self.mode & 3 == 3 && self.mode & 8 == 0 {
            return false;
        }
        if self.mode & 0x30 == 0 {
            !self.gate_high
        } else {
            self.gate_started
        }
    }

    fn increments(&mut self, ticks: u64) -> bool {
        let mut irq = false;
        for _ in 0..ticks {
            let (value, overflow) = self.count.overflowing_add(1);
            self.count = value;
            if overflow && self.mode & 0x200 != 0 && self.mode & 0x800 == 0 {
                self.mode |= 0x800;
                irq = true;
            }
            if self.count == self.compare {
                if self.mode & 0x100 != 0 && self.mode & 0x400 == 0 {
                    self.mode |= 0x400;
                    irq = true;
                }
                if self.mode & 0x40 != 0 {
                    self.count = 0;
                }
            }
        }
        irq
    }

    fn advance(&mut self, ticks: u64) -> bool {
        if !self.running() || self.mode & 3 == 3 {
            return false;
        }
        let divisor = [2, 32, 512][(self.mode & 3) as usize];
        let remainder = self.phase + ticks % divisor;
        let increments = ticks / divisor + remainder / divisor;
        self.phase = remainder % divisor;
        self.increments(increments)
    }

    fn gate(&mut self, high: bool) {
        let rising = !self.gate_high && high;
        let falling = self.gate_high && !high;
        self.gate_high = high;
        let mode = (self.mode >> 4) & 3;
        if self.mode & 4 != 0
            && (mode == 1 && rising || mode == 2 && falling || mode == 3 && (rising || falling))
        {
            self.count = 0;
            self.phase = 0;
            self.gate_started = true;
        }
    }

    pub fn next_event_clocks(&self) -> Option<u64> {
        if !self.running() || self.mode & 3 == 3 {
            return None;
        }
        let divisor = [2, 32, 512][(self.mode & 3) as usize];
        let wrap = 0x1_0000u64 - u64::from(self.count);
        let target = if self.compare > self.count {
            u64::from(self.compare - self.count)
        } else {
            wrap + u64::from(self.compare)
        };
        let increments = if self.mode & 0x100 != 0 {
            if self.mode & 0x200 != 0 {
                wrap.min(target)
            } else {
                target
            }
        } else if self.mode & 0x200 != 0 {
            wrap
        } else {
            wrap.min(target)
        };
        let ticks = increments * divisor;
        Some(ticks.saturating_sub(self.phase).max(1))
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct DmaChannel {
    pub chcr: u32,
    pub madr: u32,
    pub qwc: u32,
    pub tadr: u32,
    pub asr: [u32; 2],
    pub sadr: u32,
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Hardware {
    pub timers: [Timer; 4],
    pub intc_stat: u32,
    pub intc_mask: u32,
    pub intc_dispatched: u32,
    pub dma: [DmaChannel; 10],
    pub dma_control: u32,
    pub dma_stat: u32,
    dma_other: [u32; 5],
    dma_enable: u32,
    sif: [u32; 7],
    gif: [u32; 2],
    pub vif_mask_path3: bool,
}

pub(crate) const DMA_BASES: [u32; 10] = [
    0x8000, 0x9000, 0xa000, 0xb000, 0xb400, 0xc000, 0xc400, 0xc800, 0xd000, 0xd400,
];

impl Hardware {
    pub fn next_timer_event_clocks(&self) -> Option<u64> {
        (0..4)
            .filter_map(|i| self.timers[i].next_event_clocks())
            .min()
    }

    pub fn physical(address: u32) -> Option<u32> {
        let address = if (0x8000_0000..0xc000_0000).contains(&address) {
            address & 0x1fff_ffff
        } else {
            address
        };
        ((0x1000_0000..0x1001_0000).contains(&address)
            || (0x1200_0000..0x1200_2000).contains(&address))
        .then_some(address)
    }

    fn timer_register(offset: u32) -> Option<(usize, u32)> {
        let index = (offset / 0x800) as usize;
        (index < 4 && offset % 0x800 <= 0x30).then_some((index, offset % 0x800))
    }

    fn channel_register(offset: u32) -> Option<(usize, u32)> {
        DMA_BASES.iter().enumerate().find_map(|(i, base)| {
            (offset >= *base && offset < *base + 0x100).then_some((i, offset.wrapping_sub(*base)))
        })
    }

    pub fn read(&self, address: u32) -> Result<u32, &'static str> {
        let offset = address
            .checked_sub(0x1000_0000)
            .ok_or("unknown EE device")?;
        if let Some((index, register)) = Self::timer_register(offset) {
            let timer = &self.timers[index];
            return match register {
                0 => Ok(timer.count.into()),
                0x10 => Ok(timer.mode.into()),
                0x20 => Ok(timer.compare.into()),
                0x30 if index < 2 => Ok(timer.hold.into()),
                _ => Err("unknown EE counter register"),
            };
        }
        if let Some((index, register)) = Self::channel_register(offset) {
            let channel = &self.dma[index];
            return match register {
                0 => Ok(channel.chcr),
                0x10 => Ok(channel.madr),
                0x20 => Ok(channel.qwc),
                0x30 => Ok(channel.tadr),
                0x40 => Ok(channel.asr[0]),
                0x50 => Ok(channel.asr[1]),
                0x80 => Ok(channel.sadr),
                _ => Err("unknown EE DMA channel register"),
            };
        }
        match offset {
            0x3000 => Ok(self.gif[0]),
            0x3010 => Ok(self.gif[1]),
            0x3020 => {
                let m3r = self.gif[1] & 1;
                let m3p = if self.vif_mask_path3 { 2 } else { 0 };
                let imt = self.gif[1] & 4;
                let pse = self.gif[0] & 8;
                Ok(m3r | m3p | imt | pse)
            }
            0xe000 => Ok(self.dma_control),
            0xe010 => Ok(self.dma_stat),
            0xe020..=0xe060 if offset & 15 == 0 => {
                Ok(self.dma_other[((offset - 0xe020) / 16) as usize])
            }
            0xf000 => Ok(self.intc_stat),
            0xf010 => Ok(self.intc_mask),
            0xf200..=0xf260 if offset & 15 == 0 => Ok(self.sif[((offset - 0xf200) / 16) as usize]),
            0xf520 | 0xf590 => Ok(self.dma_enable),
            _ => Err("EE device register is not implemented"),
        }
    }

    /// CPCOND0, the condition BC0T and BC0F test: every channel that D_PCR's priority control
    /// watches (bits 0-9) has its interrupt status flag (D_STAT bits 0-9) set.
    pub fn cpcond0(&self) -> bool {
        (self.dma_stat | !self.dma_other[0]) & 0x3ff == 0x3ff
    }

    /// Returns the channel whose STR bit was written. The bus, which owns RAM,
    /// performs the transfer before reporting completion or raising its IRQ.
    pub fn write(&mut self, address: u32, value: u32) -> Result<Option<usize>, &'static str> {
        let offset = address
            .checked_sub(0x1000_0000)
            .ok_or("unknown EE device")?;
        if let Some((index, register)) = Self::timer_register(offset) {
            let timer = &mut self.timers[index];
            match register {
                0 => timer.count = value as u16,
                0x10 => {
                    timer.mode = (timer.mode & 0xc00 & !(value as u16)) | (value as u16 & 0x3ff);
                    timer.phase = 0;
                    timer.gate_started = false;
                }
                0x20 => timer.compare = value as u16,
                0x30 if index < 2 => timer.hold = value as u16,
                _ => return Err("unknown EE counter register"),
            }
            return Ok(None);
        }
        if let Some((index, register)) = Self::channel_register(offset) {
            let channel = &mut self.dma[index];
            match register {
                0 => channel.chcr = value,
                0x10 => channel.madr = value & 0x8fff_fff0,
                0x20 => channel.qwc = value & 0xffff,
                0x30 => channel.tadr = value & 0x8fff_fff0,
                0x40 => channel.asr[0] = value & 0x8fff_fff0,
                0x50 => channel.asr[1] = value & 0x8fff_fff0,
                // Only SPR channels interpret this word as a scratchpad address.
                0x80 => channel.sadr = if index >= 8 { value & 0x3ff0 } else { value },
                _ => return Err("unknown EE DMA channel register"),
            }
            return Ok((register == 0 && value & 0x100 != 0).then_some(index));
        }
        match offset {
            0x3000 => {
                if value & 1 != 0 {
                    self.gif[0] = 0;
                    self.gif[1] = 0;
                    self.vif_mask_path3 = false;
                } else {
                    self.gif[0] = value & 8;
                }
            }
            0x3010 => self.gif[1] = value & 5,
            0xe000 => self.dma_control = value,
            0xe010 => {
                self.dma_stat &= !(value & 0xffff);
                self.dma_stat ^= value & 0xffff_0000;
            }
            0xe020..=0xe060 if offset & 15 == 0 => {
                self.dma_other[((offset - 0xe020) / 16) as usize] = value
            }
            0xf000 => {
                let mask = value & 0x7fff;
                self.intc_stat &= !mask;
                self.intc_dispatched &= !mask;
            }
            0xf010 => self.intc_mask ^= value & 0x7fff,
            0xf200 | 0xf210 | 0xf240 | 0xf250 | 0xf260 => {
                self.sif[((offset - 0xf200) / 16) as usize] = value
            }
            0xf220 => self.sif[2] |= value,
            0xf230 => self.sif[3] &= !value,
            0xf590 => self.dma_enable = value,
            _ => return Err("EE device register is not implemented"),
        }
        Ok(None)
    }

    pub fn advance(&mut self, ticks: u64) {
        for (i, timer) in self.timers.iter_mut().enumerate() {
            if timer.advance(ticks) {
                self.intc_stat |= 1 << (9 + i);
            }
        }
    }

    pub fn blank(&mut self, vertical: bool, high: bool) {
        if vertical {
            let cause = if high { 2 } else { 3 };
            self.intc_stat |= 1 << cause;
            self.intc_dispatched &= !(1 << cause);
        }
        for (i, timer) in self.timers.iter_mut().enumerate() {
            if (timer.mode & 8 != 0) == vertical {
                timer.gate(high);
            }
            if !vertical && high && timer.mode & 3 == 3 && timer.running() && timer.increments(1) {
                self.intc_stat |= 1 << (9 + i);
            }
        }
    }

    pub fn irq_lines(&self) -> u32 {
        (if (self.intc_stat & !self.intc_dispatched) & self.intc_mask != 0 {
            1 << 10
        } else {
            0
        }) | (if self.dma_stat & (self.dma_stat >> 16) & 0x63ff != 0 {
            1 << 11
        } else {
            0
        })
    }

    pub fn dma_enabled(&self) -> bool {
        self.dma_control & 1 != 0 && self.dma_enable & (1 << 16) == 0
    }
    pub fn dma_complete(&mut self, channel: usize) {
        self.dma[channel].chcr &= !0x100;
        self.dma[channel].qwc = 0;
        self.dma_stat |= 1 << channel;
    }

    pub fn sif_iop_write(&mut self, index: usize, value: u32) -> Result<(), &'static str> {
        match index {
            2 => self.sif[2] &= !value,
            3 => self.sif[3] |= value,
            0 | 1 | 4..=6 => self.sif[index] = value,
            _ => return Err("unknown IOP SIF register"),
        }
        Ok(())
    }
}
