//! Type 1 Satellaview Memory Pack. Command sequences and ID fields follow
//! fullsnes, Satellaview I/O FLASH Detection and FLASH Access (Type 1,3,4).
//! The array lives after the base cassette's 32 KiB of battery RAM.

use savestate::state;

#[derive(Clone, Default)]
pub(super) struct Flash {
    mode: u8,
    setup: u8,
    errors: u8,
    busy: u32,
}

state!(Flash {
    mode,
    setup,
    errors,
    busy
});

impl Flash {
    pub fn valid(&self) -> bool {
        matches!(self.mode, 0 | 0x70 | 0x71 | 0x75 | 0x90)
            && matches!(self.setup, 0 | 0x10 | 0x20 | 0x38 | 0x72 | 0x97 | 0xa7)
            && self.errors & !0x30 == 0
            && self.busy <= 21_477_272
    }

    pub fn busy(&self) -> bool {
        self.busy != 0
    }

    /// True on a rising edge of ready. Timings are approximate. Array
    /// operations take effect when accepted, before the ready indication.
    pub fn sync(&mut self, elapsed: u64) -> bool {
        let was_busy = self.busy();
        self.busy = self
            .busy
            .saturating_sub(elapsed.min(u64::from(u32::MAX)) as u32);
        was_busy && !self.busy()
    }

    pub fn read(&self, index: usize, data: &[u8]) -> u8 {
        match self.mode {
            0x70 | 0x71 => self.errors | if self.busy() { 0 } else { 0x80 },
            0x75 if index & 0xff00 == 0xff00 && index & 1 == 0 => match index & 0xff {
                0 => b'M',
                2 => b'P',
                4 => 0,
                6 => 0x10 | (data.len() / 1024).ilog2() as u8,
                _ => 0,
            },
            0x90 => match index & 0xffff {
                0 => 0xb0, // Sharp
                2 => 0xa8,
                _ => 0,
            },
            _ => data[index],
        }
    }

    pub fn write(&mut self, index: usize, value: u8, data: &mut [u8]) {
        if self.busy() && !matches!(value, 0x70 | 0x71 | 0xff) {
            return;
        }
        let setup = std::mem::take(&mut self.setup);
        match (setup, value) {
            (0x10, byte) => {
                if byte & !data[index] != 0 {
                    self.errors |= 0x10;
                }
                data[index] &= byte;
                self.mode = 0x70;
                self.busy = 215; // about 10 us
            }
            (0x20, 0xd0) => {
                let base = index & !0xffff;
                data[base..base + 0x10000].fill(0xff);
                self.mode = 0x70;
                self.busy = 2_147_727;
            }
            (0x97 | 0xa7, 0xd0) => {
                // Initial packs have no locked sectors.
                data.fill(0xff);
                self.mode = 0x71;
                self.busy = 21_477_272;
            }
            (0x38, 0xd0) => {
                self.mode = 0x71;
                self.errors = 0;
            }
            (0x72, 0x75) => self.mode = 0x75,
            (_, 0xff) => self.mode = 0,
            (_, 0x50) => self.errors = 0,
            (_, 0x70 | 0x71 | 0x90) => self.mode = value,
            (_, 0x40) => self.setup = 0x10,
            (_, 0x10 | 0x20 | 0x38 | 0x72 | 0x97 | 0xa7) => self.setup = value,
            (0x20 | 0x97 | 0xa7, _) => self.errors |= 0x30,
            _ => {}
        }
    }
}
