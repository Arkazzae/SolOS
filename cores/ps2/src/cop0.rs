//! EE system registers and 48-entry TLB. Count advances in instruction ticks
//! until the machine scheduler supplies hardware cycles. No cache simulation.
//! Behaviour references (independent implementation):
//! https://github.com/PCSX2/pcsx2/blob/master/pcsx2/COP0.cpp
//! https://psi-rockin.github.io/ps2tek/

pub const EXL: u32 = 1 << 1;
pub const ERL: u32 = 1 << 2;
pub const BEV: u32 = 1 << 22;
pub const EIE: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TranslationFault {
    Miss,
    Invalid,
    Modified,
    Privilege,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TlbEntry {
    pub page_mask: u32,
    pub entry_hi: u32,
    pub entry_lo: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Cop0 {
    pub r: [u32; 32],
    #[serde(with = "serde_big_array::BigArray")]
    pub tlb: [TlbEntry; 48],
    /// Performance counter control (COP0 register 25, select 0) and the two counters (selects 1
    /// and 3).
    pub pccr: u32,
    pub pcr: [u32; 2],
}

impl Default for Cop0 {
    fn default() -> Self {
        let mut r = [0; 32];
        r[1] = 47;
        r[12] = 0x7040_0004;
        r[15] = 0x2e20;
        r[16] = 0x440;
        Self {
            r,
            tlb: std::array::from_fn(|i| TlbEntry {
                entry_hi: 0x8000_0000 | ((i as u32) << 13),
                ..TlbEntry::default()
            }),
            pccr: 0,
            pcr: [0; 2],
        }
    }
}

impl Cop0 {
    pub fn read(&self, index: usize) -> Option<u32> {
        if matches!(index, 24 | 25) {
            return None;
        }
        let value = *self.r.get(index)?;
        Some(if index == 12 {
            value & 0xf0c7_9c1f
        } else {
            value
        })
    }

    pub fn write(&mut self, index: usize, value: u32) -> bool {
        let value = match index {
            0 => value & 0x8000_003f,
            1 | 8 | 15 => return true,
            2 => value & 0x83ff_ffff,
            3 => value & 0x03ff_ffff,
            5 => value & 0x01ff_e000,
            6 => {
                self.r[1] = 47;
                value.min(47)
            }
            10 => value & 0xffff_e0ff,
            11 => {
                self.r[13] &= !(1 << 15);
                value
            }
            13 => (self.r[13] & !0x300) | (value & 0x300),
            16 => (value & !0xfc0) | 0x440,
            24 | 25 => return false, // Debug/performance selections need their own model.
            _ if index < 32 => value,
            _ => return false,
        };
        self.r[index] = value;
        true
    }

    /// MFC0 of register 25: `select` is the low six bits of the instruction, 0 for PCCR, 1 for
    /// PCR0 and 3 for PCR1.
    pub fn read_performance(&self, select: u32) -> Option<u32> {
        match select {
            0 => Some(self.pccr),
            1 => Some(self.pcr[0]),
            3 => Some(self.pcr[1]),
            _ => None,
        }
    }

    pub fn write_performance(&mut self, select: u32, value: u32) -> bool {
        match select {
            0 => self.pccr = value & 0x800f_fbfe,
            1 => self.pcr[0] = value,
            3 => self.pcr[1] = value,
            _ => return false,
        }
        true
    }

    /// The performance counters count while PCCR.CTE is set, each in the privilege modes its
    /// control field names (EXL, kernel, supervisor, user). One tick is one processor cycle and
    /// one instruction: the cycle event (1) of either counter, and the instruction events (single
    /// issue, completed, completed outside a delay slot) of counter 0 follow it. The other events
    /// need a pipeline and caches this model does not have, and stay at zero.
    fn count_performance(&mut self, ticks: u64) {
        if self.pccr >> 31 == 0 {
            return;
        }
        let status = self.r[12];
        let privilege = if status & EXL != 0 {
            0
        } else {
            match (status >> 3) & 3 {
                _ if status & ERL != 0 => 1,
                0 => 1,
                1 => 2,
                _ => 3,
            }
        };
        for (counter, mode_shift, event_shift) in [(0, 1, 5), (1, 11, 15)] {
            let modes = (self.pccr >> mode_shift) & 15;
            let event = (self.pccr >> event_shift) & 31;
            let counted = match counter {
                0 => matches!(event, 1 | 2 | 12 | 13),
                _ => event == 1,
            };
            if counted && modes >> privilege & 1 != 0 {
                self.pcr[counter] = self.pcr[counter].wrapping_add(ticks as u32);
            }
        }
    }

    pub fn tick(&mut self) {
        self.advance(1);
    }

    pub fn advance(&mut self, ticks: u64) {
        self.count_performance(ticks);
        let distance = u64::from(self.r[11].wrapping_sub(self.r[9]));
        let distance = if distance == 0 { 1u64 << 32 } else { distance };
        if ticks >= distance {
            self.r[13] |= 1 << 15;
        }
        self.r[9] = self.r[9].wrapping_add(ticks as u32);
        let wired = self.r[6].min(47);
        let span = u64::from(48 - wired);
        let current = u64::from(self.r[1].clamp(wired, 47) - wired);
        self.r[1] = wired + ((current + span - ticks % span) % span) as u32;
    }

    pub fn next_event_clocks(&self) -> Option<u64> {
        let distance = u64::from(self.r[11].wrapping_sub(self.r[9]));
        let distance = if distance == 0 { 1u64 << 32 } else { distance };
        Some(distance)
    }

    pub fn set_interrupt_enabled(&mut self, enabled: bool) {
        let status = self.r[12];
        if status & ((1 << 17) | EXL | ERL) != 0 || status & 0x18 == 0 {
            self.r[12] = if enabled { status | EIE } else { status & !EIE };
        }
    }

    pub fn interrupt_pending(&self) -> bool {
        let status = self.r[12];
        status & (1 | EIE | EXL | ERL) == (1 | EIE) && status & self.r[13] & 0x8c00 != 0
    }

    pub fn eret(&mut self) -> u32 {
        if self.r[12] & ERL != 0 {
            self.r[12] &= !ERL;
            self.r[30]
        } else {
            self.r[12] &= !EXL;
            self.r[14]
        }
    }

    pub fn tlb_write(&mut self, random: bool) -> bool {
        let index = self.r[if random { 1 } else { 0 }] as usize & 63;
        let Some(entry) = self.tlb.get_mut(index) else {
            return false;
        };
        *entry = TlbEntry {
            page_mask: self.r[5],
            entry_hi: self.r[10],
            entry_lo: [self.r[2], self.r[3]],
        };
        true
    }

    pub fn tlb_read(&mut self) -> bool {
        let Some(entry) = self.tlb.get(self.r[0] as usize & 63) else {
            return false;
        };
        self.r[5] = entry.page_mask;
        self.r[10] = entry.entry_hi & !(entry.page_mask | 0x1f00);
        let global = entry.entry_lo[0] & entry.entry_lo[1] & 1;
        self.r[2] = (entry.entry_lo[0] & 0x03ff_fffe) | global;
        self.r[3] = (entry.entry_lo[1] & 0x03ff_fffe) | global;
        true
    }

    pub fn tlb_probe(&mut self) {
        self.r[0] = self
            .tlb
            .iter()
            .position(|entry| Self::matches(entry, self.r[10]))
            .map_or(0x8000_0000, |index| index as u32);
    }

    fn matches(entry: &TlbEntry, address_and_asid: u32) -> bool {
        let mask = if entry.entry_lo[0] & 0x8000_0000 != 0 {
            !0x3fff
        } else {
            !(entry.page_mask | 0x1fff)
        };
        (entry.entry_hi ^ address_and_asid) & mask == 0
            && ((entry.entry_lo[0] & entry.entry_lo[1] & 1) != 0
                || entry.entry_hi & 255 == address_and_asid & 255)
    }

    /// Cache attribute for a valid read translation. Callers must still perform
    /// their normal access/dirty check first; this query changes no TLB state.
    /// KSEG0 uses Config.K0, KSEG1/ERL direct accesses and SPR are uncached.
    pub fn cache_mode(&self, address: u32) -> Option<u8> {
        self.translate(address, false).ok()?;
        if (0x8000_0000..0xa000_0000).contains(&address) {
            return Some((self.r[16] & 7) as u8);
        }
        if (0xa000_0000..0xc000_0000).contains(&address)
            || address < 0x8000_0000 && self.r[12] & ERL != 0
        {
            return Some(2);
        }
        for entry in &self.tlb {
            if !Self::matches(entry, (address & !255) | (self.r[10] & 255)) {
                continue;
            }
            if entry.entry_lo[0] & 0x8000_0000 != 0 {
                return Some(2);
            }
            let page_size = (entry.page_mask >> 1 | 0xfff) + 1;
            let odd = usize::from(address & page_size != 0);
            return Some(((entry.entry_lo[odd] >> 3) & 7) as u8);
        }
        None
    }

    pub fn translate(&self, address: u32, write: bool) -> Result<u32, TranslationFault> {
        let status = self.r[12];
        let kernel = status & (EXL | ERL) != 0 || status & 0x18 == 0;
        let supervisor = !kernel && status & 0x18 == 8;
        if (0x8000_0000..0xc000_0000).contains(&address) {
            return if kernel {
                Ok(address & 0x1fff_ffff)
            } else {
                Err(TranslationFault::Privilege)
            };
        }
        if address >= 0xe000_0000 && !kernel
            || (0xc000_0000..0xe000_0000).contains(&address) && !(kernel || supervisor)
        {
            return Err(TranslationFault::Privilege);
        }
        if address < 0x8000_0000 && status & ERL != 0 {
            return Ok(address);
        }
        for entry in &self.tlb {
            if !Self::matches(entry, (address & !255) | (self.r[10] & 255)) {
                continue;
            }
            if entry.entry_lo[0] & 0x8000_0000 != 0 {
                // SPR maps the contiguous 16 KiB scratchpad, independently of
                // the normal even/odd PFNs and their page-size fields.
                return Ok(0x7000_0000 | (address & 0x3fff));
            }
            let page_size = (entry.page_mask >> 1 | 0xfff) + 1;
            let odd = usize::from(address & page_size != 0);
            let lo = entry.entry_lo[odd];
            if lo & 2 == 0 {
                return Err(TranslationFault::Invalid);
            }
            if write && lo & 4 == 0 {
                return Err(TranslationFault::Modified);
            }
            let physical = ((lo >> 6) << 12) & !(page_size - 1);
            return Ok(physical | (address & (page_size - 1)));
        }
        Err(TranslationFault::Miss)
    }

    /// Returns the exception vector and records the architectural fault PC.
    pub fn exception(
        &mut self,
        code: u8,
        pc: u32,
        delay_slot: bool,
        address: Option<u32>,
        refill: bool,
    ) -> u32 {
        let nested = self.r[12] & EXL != 0;
        if !nested {
            self.r[14] = if delay_slot { pc.wrapping_sub(4) } else { pc };
            self.r[13] = (self.r[13] & !(1 << 31)) | if delay_slot { 1 << 31 } else { 0 };
        }
        self.r[13] = (self.r[13] & !0x7c) | (u32::from(code) << 2);
        if let Some(address) = address {
            if matches!(code, 1..=5) {
                self.r[8] = address;
            }
            if matches!(code, 1..=3) {
                self.r[4] = (self.r[4] & 0xff80_0000) | ((address >> 9) & 0x007f_fff0);
                self.r[10] = (address & 0xffff_e000) | (self.r[10] & 255);
            }
            if matches!(code, 6 | 7) {
                self.r[23] = address;
            }
        }
        self.r[12] |= EXL;
        let base = if self.r[12] & BEV != 0 {
            0xbfc0_0200
        } else {
            0x8000_0000
        };
        base + if refill && !nested {
            0
        } else if code == 0 && !nested {
            0x200
        } else {
            0x180
        }
    }
}
