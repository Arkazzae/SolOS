//! Sharp S-RTC and Epson RTC-4513. The clock comes from the host once,
//! then follows master clocks. The two boards have different serial buses,
//! month and year formats, and control registers. See fullsnes and Epson
//! RTC-4513 application manual MQ-222-02, sections 5–7.

use savestate::state;

const IDLE: u8 = 0;
const COMMAND: u8 = 1;
const WRITE: u8 = 2;
const READ: u8 = 3;
const SEEK_WRITE: u8 = 4;
const SEEK_READ: u8 = 5;

#[derive(Clone)]
pub(crate) struct Rtc {
    epson: bool,
    hz: u64,
    now: u64,
    fraction: u64,
    digits: [u8; 16],
    mode: u8,
    index: u8,
    selected: bool,
    latch: u8,
    busy: u8,
    changed: bool,
    held_tick: bool,
    adjust: u16,
}

state!(Rtc {
    now,
    fraction,
    digits,
    mode,
    index,
    selected,
    latch,
    busy,
    changed,
    held_tick,
    adjust
});

// March-based Gregorian day numbers. Day zero is 1970-01-01. Use whole
// 400-year cycles so even a very old battery file takes constant time.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month < 3);
    let m = (month + 9) % 12;
    y * 365 + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + day - 719469
}

pub(crate) fn civil(days: i64) -> (i64, u8, u8) {
    let n = days + 719468;
    let d = n.rem_euclid(146097);
    let y = (d - d / 1460 + d / 36524 - d / 146096) / 365;
    let rest = d - (365 * y + y / 4 - y / 100);
    let m = (5 * rest + 2) / 153;
    let day = rest - (153 * m + 2) / 5 + 1;
    let month = (m + 2) % 12 + 1;
    (
        n.div_euclid(146097) * 400 + y + i64::from(month < 3),
        month as u8,
        day as u8,
    )
}

impl Rtc {
    pub fn new(epson: bool, pal: bool) -> Self {
        let mut rtc = Self {
            epson,
            hz: if pal { 21_281_370 } else { 21_477_272 },
            now: 0,
            fraction: 0,
            digits: [0; 16],
            mode: if epson { IDLE } else { READ },
            index: 0,
            selected: false,
            latch: 0,
            busy: 0,
            changed: false,
            held_tick: false,
            adjust: 0,
        };
        if epson {
            rtc.digits[13..].copy_from_slice(&[2, 1, 4]); // calendar, IRQ masked, 24-hour
        }
        rtc.set_clock(946_684_800, 0); // 2000-01-01 until a host sets the clock
        rtc
    }

    pub fn valid_state(&self) -> bool {
        self.fraction < self.hz
            && self.digits.iter().all(|&d| d < 16)
            && self.latch < 16
            && self.busy <= 82
            && self.adjust <= 2685
            && if self.epson {
                self.index < 16
                    && self.mode <= SEEK_READ
                    && self.selected == (self.mode != IDLE)
                    && self.digits[13] & 8 == 0
            } else {
                self.digits[13..] == [0; 3]
                    && match self.mode {
                        READ => self.index <= 14,
                        WRITE => self.index < 12,
                        COMMAND => self.index == 0,
                        IDLE => matches!(self.index, 0 | 12),
                        _ => false,
                    }
            }
    }

    fn pair(&self, i: usize, mask: u8) -> u8 {
        self.digits[i] + 10 * (self.digits[i + 1] & mask)
    }

    fn put_pair(&mut self, i: usize, n: u8) {
        self.digits[i] = n % 10;
        self.digits[i + 1] = n / 10;
    }

    fn date(&self) -> i64 {
        let (year, month) = if self.epson {
            (2000 + i64::from(self.pair(10, 15) % 100), self.pair(8, 1))
        } else {
            (
                1000 + i64::from(self.pair(9, 15)) + 100 * i64::from(self.digits[11]),
                self.digits[8],
            )
        };
        days(
            year,
            i64::from(month.clamp(1, 12)),
            i64::from(self.pair(6, 3).clamp(1, 31)),
        )
    }

    fn put_date(&mut self, n: i64) {
        let (year, month, day) = civil(n);
        let day_ram = self.digits[7] & 4;
        self.put_pair(6, day);
        if self.epson {
            let month_ram = self.digits[9] & 6;
            self.put_pair(8, month);
            self.digits[7] |= day_ram;
            self.digits[9] |= month_ram;
            self.put_pair(10, (year % 100) as u8);
        } else {
            self.digits[8] = month;
            self.put_pair(9, (year % 100) as u8);
            self.digits[11] = ((year - 1000) / 100) as u8 & 15;
        }
    }

    fn time(&self) -> u64 {
        let hour = if self.epson && self.digits[15] & 4 == 0 {
            self.pair(4, 1) % 12 + 12 * ((self.digits[5] >> 2) & 1)
        } else {
            self.pair(4, 3) % 24
        };
        3600 * u64::from(hour) + 60 * u64::from(self.pair(2, 7)) + u64::from(self.pair(0, 7))
    }

    fn put_time(&mut self, seconds: u64) {
        let lost = if self.epson { self.digits[1] & 8 } else { 0 };
        self.put_pair(0, (seconds % 60) as u8);
        self.digits[1] |= lost;
        self.put_pair(2, (seconds / 60 % 60) as u8);
        let h = (seconds / 3600 % 24) as u8;
        if self.epson && self.digits[15] & 4 == 0 {
            self.put_pair(4, (h + 11) % 12 + 1);
            self.digits[5] |= (h / 12) << 2;
        } else {
            self.put_pair(4, h);
        }
    }

    pub fn set_clock(&mut self, seconds: u64, now: u64) {
        let day = (seconds / 86400) as i64;
        self.put_date(day);
        self.digits[12] = ((day + 4) % 7) as u8;
        self.put_time(seconds);
        self.now = now;
        self.fraction = 0;
    }

    fn advance(&mut self, seconds: u64) {
        let total = self.time() + seconds % 86400;
        let delta = (seconds / 86400 + total / 86400) as i64;
        self.put_time(total);
        if delta != 0 {
            self.digits[12] = ((i64::from(self.digits[12]) + delta) % 7) as u8;
            if !self.epson || self.digits[13] & 2 != 0 {
                // Epson keeps a two-digit year with a leap day every four years.
                let (origin, period) = if self.epson {
                    (days(2000, 1, 1), 36525)
                } else {
                    (days(1000, 1, 1), 4 * 146097)
                };
                self.put_date(origin + (self.date() - origin + delta).rem_euclid(period));
            }
        }
    }

    pub fn pass_time(&mut self, seconds: u64) {
        if seconds == 0 || self.epson && self.digits[15] & 3 != 0 {
            return;
        }
        if self.epson && self.digits[13] & 1 != 0 {
            self.held_tick = true;
        } else {
            self.changed |= self.selected;
            self.advance(seconds);
        }
    }

    pub fn sync(&mut self, now: u64) {
        let elapsed = now.saturating_sub(self.now);
        self.now = now;
        self.busy = self.busy.saturating_sub(elapsed.min(255) as u8);
        self.adjust = self.adjust.saturating_sub(elapsed.min(65535) as u16);
        if self.epson && self.digits[15] & 3 != 0 {
            return;
        }
        let old = self.fraction;
        let cycles = old + elapsed % self.hz;
        self.fraction = cycles % self.hz;
        let seconds = elapsed / self.hz + cycles / self.hz;
        if self.epson && self.digits[14] & 1 == 0 {
            let period = [0, 1, 60, 3600][usize::from(self.digits[14] >> 2)];
            // In waveform mode IRQ-F lasts 1/128 s after a carry. A
            // single sync can span several whole periods.
            let (carry, in_pulse) = if period == 0 {
                let crossed = seconds > 0 || self.fraction * 64 / self.hz != old * 64 / self.hz;
                (crossed, self.fraction * 64 % self.hz * 2 < self.hz)
            } else {
                let end = self.time() % period + seconds;
                (
                    end >= period,
                    end.is_multiple_of(period) && self.fraction * 128 < self.hz,
                )
            };
            if carry {
                self.digits[13] |= 4;
            }
            if self.digits[14] & 2 == 0 && !in_pulse {
                self.digits[13] &= !4;
            }
        }
        self.pass_time(seconds);
    }

    pub fn peek(&self, addr: u32) -> Option<u8> {
        match (self.epson, addr & 0x40ffff) {
            (false, 0x2800) => Some(match (self.mode, self.index) {
                (READ, 0 | 14) => 15,
                (READ, i) => self.digits[usize::from(i - 1)],
                _ => 0,
            }),
            (true, 0x4840) => Some(u8::from(self.selected)),
            (true, 0x4842) => Some(if self.busy == 0 { 0x80 } else { 0 }),
            (true, 0x4841) => Some(match (self.busy, self.mode) {
                (0, WRITE) => self.latch,
                (0, READ) => {
                    let mut d = self.digits[usize::from(self.index)];
                    if self.changed
                        && (matches!(self.index, 3 | 5 | 12)
                            || matches!(self.index, 7 | 9) && self.digits[13] & 2 != 0)
                    {
                        d |= 8;
                    }
                    if self.index == 13 && self.adjust != 0 {
                        d |= 8;
                    }
                    d
                }
                _ => 0,
            }),
            _ => None,
        }
    }

    pub fn read(&mut self, addr: u16, now: u64) -> Option<u8> {
        self.sync(now);
        let value = self.peek(u32::from(addr))?;
        if self.mode == READ {
            if addr == 0x2800 {
                self.index = (self.index + 1) % 15;
            } else if addr == 0x4841 && self.busy == 0 {
                if self.index == 13 {
                    self.digits[13] &= !4;
                }
                self.index = (self.index + 1) % 16;
                self.busy = 82;
            }
        }
        Some(value)
    }

    pub fn write(&mut self, addr: u16, value: u8, now: u64) {
        self.sync(now);
        let nibble = value & 15;
        match (self.epson, addr) {
            (false, 0x2801) => self.sharp(nibble),
            (true, 0x4840) => {
                self.selected = nibble & 1 != 0;
                self.mode = if self.selected { COMMAND } else { IDLE };
                self.index = 0;
                self.busy = 0;
                self.changed = false;
                if !self.selected {
                    self.digits[15] &= 6;
                }
            }
            (true, 0x4841) if self.selected && self.busy == 0 => {
                self.busy = 82; // 8 ticks at 2.097152 MHz
                self.latch = nibble;
                match self.mode {
                    COMMAND if nibble == 3 => self.mode = SEEK_WRITE,
                    COMMAND if nibble == 12 => self.mode = SEEK_READ,
                    SEEK_READ | SEEK_WRITE => {
                        self.mode = if self.mode == SEEK_READ { READ } else { WRITE };
                        self.index = nibble;
                    }
                    WRITE => {
                        self.epson_write(nibble);
                        self.index = (self.index + 1) % 16;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn sharp(&mut self, d: u8) {
        match d {
            13 => {
                self.mode = READ;
                self.index = 0;
            }
            14 => {
                self.mode = COMMAND;
                self.index = 0;
            }
            15 => {}
            _ if self.mode == COMMAND => {
                self.mode = if d == 0 { WRITE } else { IDLE };
                if d == 4 {
                    self.digits.fill(0);
                }
            }
            _ if self.mode == WRITE => {
                self.digits[usize::from(self.index)] = d;
                self.index += 1;
                if self.index == 12 {
                    self.mode = IDLE;
                    self.digits[12] = (self.date() + 4).rem_euclid(7) as u8;
                    self.fraction = 0;
                }
            }
            _ => {}
        }
    }

    fn epson_write(&mut self, d: u8) {
        match self.index {
            3 | 12 => self.digits[usize::from(self.index)] = d & 7,
            5 => {
                self.digits[5] = if self.digits[15] & 4 == 0 {
                    d & 5
                } else {
                    d & 3
                }
            }
            7 | 9 if self.digits[13] & 2 != 0 => self.digits[usize::from(self.index)] = d & 7,
            13 => {
                self.digits[13] = (self.digits[13] & 4) | (d & 3);
                if self.held_tick && d & 1 == 0 {
                    self.held_tick = false;
                    self.advance(1);
                }
                if d & 8 != 0 {
                    if self.pair(0, 7) >= 30 {
                        self.advance(60);
                    }
                    self.digits[0] = 0;
                    self.digits[1] &= 8;
                    self.fraction = 0;
                    self.adjust = self.hz.div_ceil(8000) as u16;
                }
            }
            14 => {
                self.digits[14] = d;
                if d & 1 != 0 {
                    self.digits[13] &= !4;
                }
            }
            15 => {
                self.digits[15] = d;
                if d & 1 != 0 {
                    self.digits[0] = 0;
                    self.digits[1] &= 8;
                    self.fraction = 0;
                }
            }
            i => self.digits[usize::from(i)] = d,
        }
    }

    // Only the battery-backed calendar and controls survive power-off.
    // Keep the full serial state for Quick Resume separately.
    pub fn save_battery(&self, data: &mut Vec<u8>, timestamp: u64) {
        data.extend_from_slice(if self.epson { b"EP01" } else { b"SR01" });
        data.extend_from_slice(&self.digits);
        data.extend_from_slice(&(self.fraction as u32).to_le_bytes());
        data.extend_from_slice(&timestamp.to_le_bytes());
    }

    pub fn load_battery(&mut self, data: &[u8], timestamp: u64, now: u64) -> bool {
        if data.len() != 32 || &data[..4] != if self.epson { b"EP01" } else { b"SR01" } {
            return false;
        }
        let mut next = Self::new(self.epson, self.hz == 21_281_370);
        next.digits.copy_from_slice(&data[4..20]);
        next.fraction = u64::from(u32::from_le_bytes(data[20..24].try_into().unwrap()));
        next.now = now;
        if !next.valid_state() {
            return false;
        }
        next.digits[15] &= 6;
        let saved = u64::from_le_bytes(data[24..32].try_into().unwrap());
        if saved != 0 {
            next.pass_time(timestamp.saturating_sub(saved));
        }
        *self = next;
        true
    }
}

#[cfg(test)]
#[path = "rtc_tests.rs"]
mod tests;
