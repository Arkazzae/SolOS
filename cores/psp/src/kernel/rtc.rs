//! Deterministic PSP RTC. Calendar math uses the proleptic Gregorian calendar
//! and microseconds since 0001-01-01, independently of the host timezone.
//! ABI: https://github.com/pspdev/pspsdk/blob/master/src/rtc/psprtc.h
//! Tick epoch: https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceRtc.cpp
//!
//! Accumulative time is a separate unsigned microsecond counter, independent
//! of calendar settings: host-provided time already accumulated at virtual boot
//! plus elapsed guest time. A fresh virtual console starts at zero. Its physical
//! PSP battery-reset origin/persistence is not reconstructed; hosts can restore
//! a prior base explicitly. Addition wraps at the fixed-width u64 boundary.
//! SDK semantics and no-argument u64 ABI:
//! https://docs.rs/pspsdk/0.0.2/src/pspsdk/sys/time.rs.html#235-247
//! Original SDK alias NIDs:
//! https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/rtc/sceRtc.S#L14

use super::{Kernel, KernelError};
use crate::{Cpu, Import, Memory};

const SECOND: u64 = 1_000_000;
const DAY: u64 = 86_400 * SECOND;
const UNIX_EPOCH: u64 = 62_135_596_800 * SECOND;
const VALUE: u32 = 0x8000_01fe;
const ADDRESS: u32 = 0x8002_00d3;

fn leap(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}
fn month_days(year: u32, month: u32) -> u32 {
    match month {
        2 => 28 + u32::from(leap(year)),
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => 0,
    }
}
fn year_days(year: u32) -> u64 {
    let y = u64::from(year - 1);
    y * 365 + y / 4 - y / 100 + y / 400
}
fn pointer(memory: &Memory, address: u32, size: usize) -> bool {
    address != 0 && address & 3 == 0 && memory.check_range(address, size).is_ok()
}
fn tick(memory: &Memory, address: u32) -> Result<u64, KernelError> {
    Ok(u64::from(memory.read_u32(address)?) | (u64::from(memory.read_u32(address + 4)?) << 32))
}
#[derive(Debug, PartialEq, Eq)]
struct Date {
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    micros: u32,
}
impl Date {
    fn read(memory: &Memory, address: u32) -> Result<Self, KernelError> {
        let mut parts = [0; 6];
        for (i, p) in parts.iter_mut().enumerate() {
            *p = u32::from(memory.read_u16(address + i as u32 * 2)?);
        }
        Ok(Self {
            year: parts[0],
            month: parts[1],
            day: parts[2],
            hour: parts[3],
            minute: parts[4],
            second: parts[5],
            micros: memory.read_u32(address + 12)?,
        })
    }
    fn valid(&self) -> i32 {
        if !(1..=9999).contains(&self.year) {
            -1
        } else if !(1..=12).contains(&self.month) {
            -2
        } else if self.day == 0 || self.day > month_days(self.year, self.month) {
            -3
        } else if self.hour > 23 {
            -4
        } else if self.minute > 59 {
            -5
        } else if self.second > 59 {
            -6
        } else if self.micros >= 1_000_000 {
            -7
        } else {
            0
        }
    }
    fn to_tick(&self) -> u64 {
        let days = year_days(self.year)
            + (1..self.month)
                .map(|m| u64::from(month_days(self.year, m)))
                .sum::<u64>()
            + u64::from(self.day - 1);
        days * DAY
            + u64::from(self.hour * 3600 + self.minute * 60 + self.second) * SECOND
            + u64::from(self.micros)
    }
    fn from_tick(value: u64) -> Option<Self> {
        let days = value / DAY;
        if days >= year_days(10000) {
            return None;
        }
        let (mut lo, mut hi) = (1, 10000);
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if year_days(mid) <= days {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let mut remaining = days - year_days(lo);
        let mut month = 1;
        while remaining >= u64::from(month_days(lo, month)) {
            remaining -= u64::from(month_days(lo, month));
            month += 1;
        }
        let seconds = value % DAY / SECOND;
        Some(Self {
            year: lo,
            month,
            day: remaining as u32 + 1,
            hour: (seconds / 3600) as u32,
            minute: (seconds / 60 % 60) as u32,
            second: (seconds % 60) as u32,
            micros: (value % SECOND) as u32,
        })
    }
    fn write(&self, memory: &mut Memory, address: u32) -> Result<(), KernelError> {
        let mut data = [0; 16];
        for (i, n) in [
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.second,
        ]
        .iter()
        .enumerate()
        {
            data[i * 2..i * 2 + 2].copy_from_slice(&(*n as u16).to_le_bytes());
        }
        data[12..].copy_from_slice(&self.micros.to_le_bytes());
        memory.load(address, &data)?;
        Ok(())
    }
}
impl Kernel {
    pub(crate) fn rtc_supports(import: &Import) -> bool {
        import.library == "sceRtc"
            && matches!(
                import.nid,
                0xc41c_2853
                    | 0x011f_03c1
                    | 0x029c_a3b3
                    | 0x3f7a_d767
                    | 0x4cfa_57b0
                    | 0xe7c2_7d1b
                    | 0x3488_5e0d
                    | 0x7792_42a2
                    | 0x4230_7a17
                    | 0x05ef_322c
                    | 0x4b1b_5e82
                    | 0x7ed2_9e40
                    | 0x6ff4_0acc
                    | 0x9ed0_ae87
                    | 0x44f4_5e05
                    | 0x26d2_5a5d
                    | 0xf2a4_afe5
                    | 0xe660_5bca
                    | 0x26d7_a24a
                    | 0xe51b_4b7a
                    | 0xcf3a_2ca8
                    | 0x3607_5567
            )
    }
    pub(crate) fn rtc_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        let a = &cpu.r[4..8];
        match import.nid {
            // GetDosTime(date, dos time): a ScePspDateTime (six u16 fields) to the FAT format, the years
            // DOS can hold only (after PPSSPP's sceRtc; Metal Gear Solid: Peace Walker).
            0x3607_5567 => {
                if !pointer(memory, a[0], 16) || !pointer(memory, a[1], 4) {
                    return Ok(u32::MAX);
                }
                let field = |i: u32| memory.read_u16(a[0] + 2 * i).map(u32::from);
                let (year, month, day) = (field(0)?, field(1)?, field(2)?);
                let (hour, minute, second) = (field(3)?, field(4)?, field(5)?);
                if year < 1980 {
                    memory.write_u32(a[1], 0)?;
                    return Ok(u32::MAX);
                }
                if year >= 2108 {
                    memory.write_u32(a[1], 0xff9f_bf7d)?;
                    return Ok(u32::MAX);
                }
                let date = ((year - 1980) & 0x7f) << 9 | (month & 0xf) << 5 | day & 0x1f;
                let time = (hour & 0x1f) << 11 | (minute & 0x3f) << 5 | (second >> 1) & 0x1f;
                memory.write_u32(a[1], date << 16 | time)?;
                Ok(0)
            }
            // PSPSDK psprtc.h/sceRtc.S: ticks, us, seconds and minutes
            // take a 64-bit count in a3:a2. Hours/days/weeks take signed
            // 32-bit a2; a3 is unrelated. Hardware arithmetic.expected
            // confirms fixed-width wrap, negative intervals and no date clamp.
            // https://github.com/hrydgard/pspautotests/blob/master/tests/rtc/arithmetic.expected
            0x44f4_5e05 | 0x26d2_5a5d | 0xf2a4_afe5 | 0xe660_5bca | 0x26d7_a24a | 0xe51b_4b7a
            | 0xcf3a_2ca8 => {
                if !pointer(memory, a[0], 8) || !pointer(memory, a[1], 8) {
                    return Ok(ADDRESS);
                }
                let (count, scale) = match import.nid {
                    0x44f4_5e05 | 0x26d2_5a5d => (u64::from(a[2]) | u64::from(a[3]) << 32, 1),
                    0xf2a4_afe5 => (u64::from(a[2]) | u64::from(a[3]) << 32, SECOND),
                    0xe660_5bca => (u64::from(a[2]) | u64::from(a[3]) << 32, 60 * SECOND),
                    0x26d7_a24a => (a[2] as i32 as i64 as u64, 3600 * SECOND),
                    0xe51b_4b7a => (a[2] as i32 as i64 as u64, 86400 * SECOND),
                    _ => (a[2] as i32 as i64 as u64, 7 * 86400 * SECOND),
                };
                let result = tick(memory, a[1])?.wrapping_add(count.wrapping_mul(scale));
                memory.load(a[0], &result.to_le_bytes())?;
                Ok(0)
            }
            0xc41c_2853 => Ok(SECOND as u32),
            0x011f_03c1 | 0x029c_a3b3 => {
                // This is elapsed console time, not a status code or an alias
                // of the calendar tick. The old misspelled import is the same
                // firmware function. Return its full 64 bits in v1:v0.
                let value = self.rtc_accumulative_base_us.wrapping_add(self.clock_us);
                cpu.r[3] = (value >> 32) as u32;
                Ok(value as u32)
            }
            0x4230_7a17 => Ok(u32::from(leap(a[0]))),
            0x05ef_322c => Ok(if a[0] != 0 && (1..=12).contains(&a[1]) {
                month_days(a[0], a[1])
            } else {
                0x8000_01ff
            }),
            0x3f7a_d767 | 0x4cfa_57b0 | 0xe7c2_7d1b => {
                let size = if import.nid == 0x3f7a_d767 { 8 } else { 16 };
                if !pointer(memory, a[0], size) {
                    return Ok(ADDRESS);
                }
                let base = u128::from(self.rtc_epoch_seconds) * u128::from(SECOND)
                    + u128::from(self.clock_us)
                    + u128::from(UNIX_EPOCH);
                let offset = if import.nid == 0x4cfa_57b0 {
                    a[1] as i32
                } else if import.nid == 0xe7c2_7d1b {
                    self.rtc_timezone_minutes
                } else {
                    0
                };
                let adjusted = base as i128 + i128::from(offset) * 60 * i128::from(SECOND);
                let Ok(value) = u64::try_from(adjusted) else {
                    return Ok(VALUE);
                };
                if import.nid == 0x3f7a_d767 {
                    memory.load(a[0], &value.to_le_bytes())?;
                } else if let Some(date) = Date::from_tick(value) {
                    date.write(memory, a[0])?;
                } else {
                    return Ok(VALUE);
                }
                Ok(0)
            }
            0x3488_5e0d | 0x7792_42a2 => {
                if !pointer(memory, a[0], 8) || !pointer(memory, a[1], 8) {
                    return Ok(ADDRESS);
                }
                let value = i128::from(tick(memory, a[0])?);
                let offset = i128::from(self.rtc_timezone_minutes) * 60 * i128::from(SECOND);
                let result = if import.nid == 0x3488_5e0d {
                    value + offset
                } else {
                    value - offset
                };
                let Ok(result) = u64::try_from(result) else {
                    return Ok(VALUE);
                };
                memory.load(a[1], &result.to_le_bytes())?;
                Ok(0)
            }
            0x4b1b_5e82 => {
                if !pointer(memory, a[0], 16) {
                    return Ok(ADDRESS);
                }
                Ok(Date::read(memory, a[0])?.valid() as u32)
            }
            0x7ed2_9e40 => {
                if !pointer(memory, a[0], 16) || !pointer(memory, a[1], 8) {
                    return Ok(ADDRESS);
                }
                let Some(date) = Date::from_tick(tick(memory, a[1])?) else {
                    return Ok(VALUE);
                };
                date.write(memory, a[0])?;
                Ok(0)
            }
            0x6ff4_0acc => {
                if !pointer(memory, a[0], 16) || !pointer(memory, a[1], 8) {
                    return Ok(ADDRESS);
                }
                let date = Date::read(memory, a[0])?;
                if date.valid() != 0 {
                    return Ok(VALUE);
                }
                memory.load(a[1], &date.to_tick().to_le_bytes())?;
                Ok(0)
            }
            0x9ed0_ae87 => {
                if !pointer(memory, a[0], 8) || !pointer(memory, a[1], 8) {
                    return Ok(ADDRESS);
                }
                Ok(match tick(memory, a[0])?.cmp(&tick(memory, a[1])?) {
                    std::cmp::Ordering::Less => u32::MAX,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                })
            }
            _ => unreachable!(),
        }
    }
}
