//! ARM7 GPIO interface to the DS's S-35180-compatible calendar clock.
//!
//! Time advances only with emulated ARM9 master ticks. Serial commands
//! accept both bit orders used by DS software; data bytes are LSB first.
//! Alarm, correction and free registers retain their contents, but alarm
//! and periodic interrupt output and crystal frequency correction are not
//! implemented.

use savestate::state;

pub const MASTER_HZ: u64 = 67_027_964;
const UNIX_2000: u64 = 946_684_800;
const CYCLE_SECONDS: u64 = 36_525 * 86_400;

#[derive(Clone)]
pub struct Rtc {
    seconds: u64,
    subsecond: u64,
    weekday: u8,
    status1: u8,
    status2: u8,
    alarm1: [u8; 3],
    alarm2: [u8; 3],
    correction: u8,
    free: u8,
    gpio: u8,
    selected: bool,
    command: u8,
    command_bits: u8,
    command_valid: bool,
    reading: bool,
    input: u8,
    input_bits: u8,
    parameter: u8,
    output: [u8; 7],
    output_len: u8,
    output_position: u8,
    data_bit: bool,
}

state!(Rtc {
    seconds,
    subsecond,
    weekday,
    status1,
    status2,
    alarm1,
    alarm2,
    correction,
    free,
    gpio,
    selected,
    command,
    command_bits,
    command_valid,
    reading,
    input,
    input_bits,
    parameter,
    output,
    output_len,
    output_position,
    data_bit
});

fn bcd(value: u8) -> u8 {
    ((value / 10) << 4) | (value % 10)
}
fn unbcd(value: u8) -> Option<u8> {
    (value & 15 < 10 && value >> 4 < 10).then_some((value >> 4) * 10 + (value & 15))
}
fn month_days(year: u8, month: u8) -> u8 {
    match month {
        2 => {
            if year.is_multiple_of(4) {
                29
            } else {
                28
            }
        }
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Rtc {
    pub fn new() -> Self {
        Self {
            seconds: 0,
            subsecond: 0,
            weekday: 6,
            status1: 2,
            status2: 0,
            alarm1: [0; 3],
            alarm2: [0; 3],
            correction: 0,
            free: 0,
            gpio: 0x60,
            selected: false,
            command: 0,
            command_bits: 0,
            command_valid: false,
            reading: false,
            input: 0,
            input_bits: 0,
            parameter: 0,
            output: [0; 7],
            output_len: 0,
            output_position: 0,
            data_bit: true,
        }
    }

    /// Supplies wall-clock time as Unix seconds; dates repeat every 100
    /// years, matching the chip's two-digit year register.
    pub fn set_clock(&mut self, seconds: u64) {
        let since_2000 = seconds.saturating_sub(UNIX_2000);
        self.seconds = since_2000 % CYCLE_SECONDS;
        self.subsecond = 0;
        self.weekday = ((since_2000 / 86_400 + 6) % 7) as u8;
    }

    /// Elapsed master ticks, not an absolute timestamp.
    pub fn advance(&mut self, master_ticks: u64) {
        // Most steps stay within the current second.
        let short = self.subsecond.saturating_add(master_ticks);
        if short < MASTER_HZ {
            self.subsecond = short;
            return;
        }
        let phase = u128::from(self.subsecond) + u128::from(master_ticks);
        let passed = (phase / u128::from(MASTER_HZ)) as u64;
        self.subsecond = (phase % u128::from(MASTER_HZ)) as u64;
        let total = self.seconds + passed;
        let days = total / 86_400 - self.seconds / 86_400;
        self.seconds = total % CYCLE_SECONDS;
        self.weekday = ((u64::from(self.weekday) + days) % 7) as u8;
    }

    pub fn read(&self) -> u8 {
        let bit = if self.gpio & 0x10 != 0 {
            self.gpio & 1 != 0
        } else {
            self.data_bit
        };
        self.gpio & !1 | u8::from(bit)
    }

    pub fn write(&mut self, value: u8) {
        // CS and SCK are driven only when their GPIO directions are outputs.
        let selected = value & 0x44 == 0x44;
        let old_clock = self.gpio & 0x22 == 0x22;
        let clock = value & 0x22 == 0x22;
        self.gpio = value;
        if !selected {
            self.selected = false;
            self.data_bit = true;
            return;
        }
        if !self.selected {
            self.selected = true;
            self.command = 0;
            self.command_bits = 0;
            self.command_valid = false;
            self.input = 0;
            self.input_bits = 0;
            self.parameter = 0;
            self.output_len = 0;
            self.output_position = 0;
            self.data_bit = true;
            return;
        }
        if !old_clock && clock && value & 0x10 != 0 {
            if self.command_bits < 8 {
                self.command |= (value & 1) << self.command_bits;
                self.command_bits += 1;
                if self.command_bits == 8 {
                    self.start_command();
                }
            } else if self.command_valid && !self.reading {
                self.input |= (value & 1) << self.input_bits;
                self.input_bits += 1;
                if self.input_bits == 8 {
                    self.write_parameter(self.input);
                    self.parameter = self.parameter.saturating_add(1);
                    self.input = 0;
                    self.input_bits = 0;
                }
            }
        } else if old_clock && !clock && value & 0x10 == 0 && self.command_valid && self.reading {
            if self.output_position < self.output_len * 8 {
                let position = self.output_position as usize;
                self.data_bit = self.output[position / 8] & (1 << (position & 7)) != 0;
                self.output_position += 1;
            } else {
                self.data_bit = true;
            }
        }
    }

    fn start_command(&mut self) {
        if self.command & 0xf0 != 0x60 {
            self.command = self.command.reverse_bits();
        }
        self.command_valid = self.command & 0xf0 == 0x60;
        self.reading = self.command & 1 != 0;
        self.output = [0; 7];
        if !self.command_valid || !self.reading {
            return;
        }
        self.output_len = match self.command >> 1 & 7 {
            0 => {
                self.output[0] = self.status1 & !1;
                self.status1 &= !0xb0; // POC and interrupt flags clear on read.
                1
            }
            1 => {
                self.output[0] = self.status2;
                1
            }
            2 => {
                self.output = self.date();
                7
            }
            3 => {
                let date = self.date();
                self.output[..3].copy_from_slice(&date[4..7]);
                3
            }
            4 => {
                self.output[..3].copy_from_slice(&self.alarm1);
                3
            }
            5 => {
                self.output[..3].copy_from_slice(&self.alarm2);
                3
            }
            6 => {
                self.output[0] = self.correction;
                1
            }
            _ => {
                self.output[0] = self.free;
                1
            }
        };
    }

    fn date(&self) -> [u8; 7] {
        let mut days = self.seconds / 86_400;
        let mut year = 0u8;
        loop {
            let length = if year.is_multiple_of(4) { 366 } else { 365 };
            if days < length {
                break;
            }
            days -= length;
            year += 1;
        }
        let mut month = 1;
        while days >= u64::from(month_days(year, month)) {
            days -= u64::from(month_days(year, month));
            month += 1;
        }
        let hour = (self.seconds / 3600 % 24) as u8;
        let encoded_hour = bcd(if self.status1 & 2 != 0 {
            hour
        } else {
            hour % 12
        }) | if hour >= 12 { 0x40 } else { 0 };
        [
            bcd(year),
            bcd(month),
            bcd(days as u8 + 1),
            self.weekday,
            encoded_hour,
            bcd((self.seconds / 60 % 60) as u8),
            bcd((self.seconds % 60) as u8),
        ]
    }

    fn write_parameter(&mut self, value: u8) {
        let index = usize::from(self.parameter);
        match self.command >> 1 & 7 {
            0 if index == 0 => {
                if value & 1 != 0 {
                    self.seconds = 0;
                    self.subsecond = 0;
                    self.weekday = 0;
                    self.status2 = 0;
                    self.alarm1 = [0; 3];
                    self.alarm2 = [0; 3];
                    self.correction = 0;
                    self.free = 0;
                    self.status1 = 0;
                }
                self.status1 = self.status1 & 0xf0 | value & 0x0e;
            }
            1 if index == 0 => self.status2 = value,
            2 if index < 7 => {
                self.output[index] = value;
                if index == 6 {
                    self.write_date(self.output);
                }
            }
            3 if index < 3 => {
                self.output[index] = value;
                if index == 2 {
                    let mut date = self.date();
                    date[4..7].copy_from_slice(&self.output[..3]);
                    self.write_date(date);
                }
            }
            4 if index < 3 => self.alarm1[index] = value,
            5 if index < 3 => self.alarm2[index] = value,
            6 if index == 0 => self.correction = value,
            7 if index == 0 => self.free = value,
            _ => {}
        }
    }

    fn write_date(&mut self, date: [u8; 7]) {
        let mut values = [0; 7];
        for (i, value) in date.into_iter().enumerate() {
            let Some(decoded) = unbcd(if i == 4 { value & 0x3f } else { value }) else {
                return;
            };
            values[i] = decoded;
        }
        let (year, month, day, weekday, mut hour, minute, second) = (
            values[0], values[1], values[2], values[3], values[4], values[5], values[6],
        );
        if !(1..=12).contains(&month)
            || day == 0
            || day > month_days(year, month)
            || weekday > 6
            || minute > 59
            || second > 59
        {
            return;
        }
        if self.status1 & 2 == 0 {
            if hour > 11 {
                return;
            }
            hour += if date[4] & 0x40 != 0 { 12 } else { 0 };
        }
        if hour > 23 {
            return;
        }
        let mut days = 0u64;
        for y in 0..year {
            days += if y % 4 == 0 { 366 } else { 365 };
        }
        for m in 1..month {
            days += u64::from(month_days(year, m));
        }
        days += u64::from(day - 1);
        self.seconds =
            days * 86_400 + u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second);
        self.subsecond = 0;
        self.weekday = weekday;
    }

    pub fn valid(&self) -> bool {
        self.seconds < CYCLE_SECONDS
            && self.subsecond < MASTER_HZ
            && self.weekday < 7
            && self.command_bits <= 8
            && self.input_bits < 8
            && self.output_len <= 7
            && self.output_position <= 56
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(rtc: &mut Rtc) {
        rtc.write(0x62);
        rtc.write(0x66);
    }
    fn end(rtc: &mut Rtc) {
        rtc.write(0x62);
    }
    fn send(rtc: &mut Rtc, value: u8, msb: bool) {
        for i in 0..8 {
            let bit = (value >> if msb { 7 - i } else { i }) & 1;
            rtc.write(0x74 | bit);
            rtc.write(0x76 | bit);
        }
    }
    fn receive(rtc: &mut Rtc) -> u8 {
        let mut value = 0;
        for i in 0..8 {
            rtc.write(0x64);
            rtc.write(0x66);
            value |= (rtc.read() & 1) << i;
        }
        value
    }
    fn read(rtc: &mut Rtc, register: u8, count: usize, msb: bool) -> Vec<u8> {
        begin(rtc);
        send(rtc, 0x61 | register << 1, msb);
        let result = (0..count).map(|_| receive(rtc)).collect();
        end(rtc);
        result
    }
    fn write(rtc: &mut Rtc, register: u8, bytes: &[u8]) {
        begin(rtc);
        send(rtc, 0x60 | register << 1, true);
        for &value in bytes {
            send(rtc, value, false);
        }
        end(rtc);
    }

    #[test]
    fn serial_commands_accept_both_orders_and_return_bcd_date() {
        let mut rtc = Rtc::new();
        for msb in [false, true] {
            assert_eq!(read(&mut rtc, 0, 1, msb), [2]);
            assert_eq!(read(&mut rtc, 2, 7, msb), [0, 1, 1, 6, 0, 0, 0]);
        }
    }

    #[test]
    fn elapsed_master_ticks_cross_leap_day_and_preserve_fractional_seconds() {
        let mut rtc = Rtc::new();
        write(&mut rtc, 2, &[0x24, 0x02, 0x28, 3, 0x63, 0x59, 0x59]);
        rtc.advance(MASTER_HZ - 1);
        assert_eq!(read(&mut rtc, 3, 3, true), [0x63, 0x59, 0x59]);
        rtc.advance(1);
        assert_eq!(read(&mut rtc, 2, 7, true), [0x24, 0x02, 0x29, 4, 0, 0, 0]);
        rtc.advance(MASTER_HZ * 86_400);
        assert_eq!(read(&mut rtc, 2, 7, true), [0x24, 3, 1, 5, 0, 0, 0]);
    }

    #[test]
    fn host_clock_and_twelve_hour_time_writes_round_trip() {
        let mut rtc = Rtc::new();
        rtc.set_clock(1_793_328_245); // 2026-10-30 02:44:05 UTC.
        assert_eq!(
            read(&mut rtc, 2, 7, true),
            [0x26, 0x10, 0x30, 5, 0x02, 0x44, 0x05]
        );
        write(&mut rtc, 0, &[0]); // 12-hour mode.
        write(&mut rtc, 3, &[0x41, 0x23, 0x45]); // 1:23:45 PM.
        assert_eq!(read(&mut rtc, 3, 3, true), [0x41, 0x23, 0x45]);
        write(&mut rtc, 0, &[2]);
        assert_eq!(read(&mut rtc, 3, 3, true), [0x53, 0x23, 0x45]);
    }

    #[test]
    fn chip_select_edges_discard_partial_commands_and_direction_controls_data() {
        let mut rtc = Rtc::new();
        begin(&mut rtc);
        send(&mut rtc, 0x6e, true); // free-register write.
        for bit in [1, 1, 1] {
            rtc.write(0x74 | bit);
            rtc.write(0x76 | bit);
        }
        end(&mut rtc);
        assert_eq!(read(&mut rtc, 7, 1, true), [0]);
        write(&mut rtc, 7, &[0xa5]);
        assert_eq!(read(&mut rtc, 7, 1, true), [0xa5]);
        rtc.write(0x71);
        assert_eq!(rtc.read() & 1, 1);
        rtc.write(0x70);
        assert_eq!(rtc.read() & 1, 0);
        // With CS configured as input, clock pulses cannot start a command.
        rtc.write(0x26);
        for i in 0..8 {
            let bit = (0x61 >> i) & 1;
            rtc.write(0x34 | bit);
            rtc.write(0x36 | bit);
        }
        end(&mut rtc);
        assert_eq!(read(&mut rtc, 0, 1, true), [2]);
    }

    #[test]
    fn invalid_bcd_date_is_ignored_and_reset_reinitializes_registers() {
        let mut rtc = Rtc::new();
        write(&mut rtc, 2, &[0x23, 2, 0x29, 2, 0, 0, 0]); // 2023 was not leap.
        assert_eq!(read(&mut rtc, 2, 7, true), [0, 1, 1, 6, 0, 0, 0]);
        write(&mut rtc, 1, &[0x47]);
        write(&mut rtc, 7, &[0xa5]);
        write(&mut rtc, 0, &[3]); // reset, keep 24-hour mode.
        assert_eq!(read(&mut rtc, 0, 1, true), [2]);
        assert_eq!(read(&mut rtc, 1, 1, true), [0]);
        assert_eq!(read(&mut rtc, 7, 1, true), [0]);
    }

    #[test]
    fn state_keeps_fractional_time_and_partial_serial_transfers() {
        use savestate::State;
        let mut rtc = Rtc::new();
        rtc.advance(MASTER_HZ - 2);
        begin(&mut rtc);
        send(&mut rtc, 0x65, true);
        assert_eq!(receive(&mut rtc), 0);
        let mut bytes = Vec::new();
        rtc.save(&mut bytes);
        let mut restored = Rtc::new();
        restored.load(&mut bytes.as_slice()).unwrap();
        assert!(restored.valid());
        assert_eq!(receive(&mut restored), 1);
        end(&mut restored);
        restored.advance(2);
        assert_eq!(read(&mut restored, 3, 3, true), [0, 0, 1]);
    }
}
