//! Timers, inter-processor queues, arithmetic unit and the ARM7 SPI bus.

use savestate::{State, state};

#[derive(Clone, Copy, Default)]
pub struct Timer {
    pub reload: u16,
    pub control: u16,
    pub counter: u16,
    phase: u64,
}
state!(Timer {
    reload,
    control,
    counter,
    phase
});

impl Timer {
    pub fn next_overflow(&self, cascade: bool) -> u64 {
        if self.control & 0x80 == 0 || cascade && self.control & 4 != 0 {
            return u64::MAX;
        }
        let shift = [0, 6, 8, 10][(self.control & 3) as usize];
        ((0x10000 - u64::from(self.counter)) << shift) - self.phase.min((1 << shift) - 1)
    }
    pub fn write_control(&mut self, value: u16) {
        if self.control & 0x80 == 0 && value & 0x80 != 0 {
            self.counter = self.reload;
            self.phase = 0;
        }
        self.control = value & 0xc7;
    }

    /// Returns overflows, including multiple reloads during a long halt.
    pub fn tick(&mut self, cycles: u64, previous: u64, cascade: bool) -> u64 {
        if self.control & 0x80 == 0 {
            return 0;
        }
        let ticks = if cascade && self.control & 4 != 0 {
            previous
        } else {
            let shift = [0, 6, 8, 10][(self.control & 3) as usize];
            self.phase += cycles;
            let ticks = self.phase >> shift;
            self.phase &= (1 << shift) - 1;
            ticks
        };
        let total = u64::from(self.counter) + ticks;
        if total < 0x10000 {
            self.counter = total as u16;
            return 0;
        }
        let period = 0x10000 - u64::from(self.reload);
        let overflows = 1 + (total - 0x10000) / period;
        self.counter = (u64::from(self.reload) + (total - 0x10000) % period) as u16;
        overflows
    }
}

#[derive(Clone, Default)]
pub struct Ipc {
    pub sync: [u16; 2],
    pub control: [u16; 2],
    words: [[u32; 16]; 2],
    head: [usize; 2],
    len: [usize; 2],
    last: [u32; 2],
}
state!(Ipc {
    sync,
    control,
    words,
    head,
    len,
    last
});

impl Ipc {
    pub fn sync_read(&self, core: usize) -> u16 {
        (self.sync[core] & 0x4f00) | ((self.sync[core ^ 1] >> 8) & 15)
    }
    pub fn sync_write(&mut self, core: usize, value: u16) -> bool {
        self.sync[core] = value & 0x4f00;
        value & 0x2000 != 0 && self.sync[core ^ 1] & 0x4000 != 0
    }
    pub fn control_read(&self, core: usize) -> u16 {
        self.control[core]
            | u16::from(self.len[core] == 0)
            | (u16::from(self.len[core] == 16) << 1)
            | (u16::from(self.len[core ^ 1] == 0) << 8)
            | (u16::from(self.len[core ^ 1] == 16) << 9)
    }
    pub fn control_write(&mut self, core: usize, value: u16) {
        let error = if value & 0x4000 != 0 {
            0
        } else {
            self.control[core] & 0x4000
        };
        self.control[core] = (value & 0x8404) | error;
        if value & 8 != 0 {
            self.head[core] = 0;
            self.len[core] = 0;
            self.last[core ^ 1] = 0;
        }
    }
    /// Level IRQ sources, latched into IF by the bus.
    pub fn irqs(&self, core: usize) -> u32 {
        (u32::from(self.len[core] == 0 && self.control[core] & 4 != 0) << 17)
            | (u32::from(self.len[core ^ 1] != 0 && self.control[core] & 0x400 != 0) << 18)
    }
    pub fn send(&mut self, core: usize, value: u32) {
        if self.control[core] & 0x8000 == 0 {
            return;
        }
        if self.len[core] == 16 {
            self.control[core] |= 0x4000;
            return;
        }
        self.words[core][(self.head[core] + self.len[core]) & 15] = value;
        self.len[core] += 1;
    }
    pub fn receive(&mut self, core: usize) -> u32 {
        let sender = core ^ 1;
        if self.len[sender] == 0 {
            self.control[core] |= 0x4000;
            return self.last[core];
        }
        let value = self.words[sender][self.head[sender]];
        if self.control[core] & 0x8000 != 0 {
            self.head[sender] = (self.head[sender] + 1) & 15;
            self.len[sender] -= 1;
            self.last[core] = value;
        }
        value
    }
    pub fn valid(&self) -> bool {
        self.head.iter().all(|&n| n < 16) && self.len.iter().all(|&n| n <= 16)
    }
}

#[derive(Clone)]
pub struct Spi {
    pub control: u16,
    pub data: u8,
    pub firmware: Vec<u8>,
    command: u8,
    position: u32,
    address: u32,
    selected: bool,
    device: u8,
    touch_value: u16,
    pub touch_x: u16,
    pub touch_y: u16,
    pub touching: bool,
    power: [u8; 8],
    /// Firmware flash write-enable latch (status bit 1).
    write_latch: bool,
    /// A write or erase is under way; the latch drops at chip-select release.
    flash_busy: bool,
}
state!(Spi {
    control,
    data,
    command,
    position,
    address,
    selected,
    device,
    touch_value,
    touch_x,
    touch_y,
    touching,
    power,
    firmware,
    write_latch,
    flash_busy
});

pub fn crc16(mut crc: u16, data: &[u8]) -> u16 {
    for &byte in data {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0xa001 } else { 0 };
        }
    }
    crc
}

impl Spi {
    pub fn new() -> Self {
        let mut firmware = vec![0xff; 0x40000];
        firmware[0x20..0x22].copy_from_slice(&0x7fc0u16.to_le_bytes());
        // Generated personal settings, not a Nintendo firmware image.
        let mut settings = [0u8; 0x100];
        settings[0] = 5;
        settings[2] = 7;
        settings[3] = 1;
        settings[4] = 1;
        for (i, ch) in "Sol".encode_utf16().enumerate() {
            settings[6 + i * 2..8 + i * 2].copy_from_slice(&ch.to_le_bytes());
        }
        settings[0x1a] = 3;
        for (offset, value) in [
            (0x58, 0x200u16),
            (0x5a, 0x200),
            (0x5e, 0xe00),
            (0x60, 0xe00),
        ] {
            settings[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        }
        settings[0x5c] = 32;
        settings[0x5d] = 24;
        settings[0x62] = 224;
        settings[0x63] = 168;
        settings[0x64] = 1; // English; normal startup.
        settings[0x70] = 1;
        let crc = crc16(0xffff, &settings[..0x70]);
        settings[0x72..0x74].copy_from_slice(&crc.to_le_bytes());
        firmware[0x3fe00..0x3ff00].copy_from_slice(&settings);
        firmware[0x3ff00..].copy_from_slice(&settings);
        // Three deleted/unconfigured connection records are still valid
        // firmware data. Erased 0xff pages have invalid CRCs, causing games
        // to report lost WFC user information before they reach their menu.
        for base in [0x3fa00, 0x3fb00, 0x3fc00] {
            let block = &mut firmware[base..base + 0x100];
            block.fill(0);
            block[0xe7] = 0xff;
            let crc = crc16(0, &block[..0xfe]);
            block[0xfe..].copy_from_slice(&crc.to_le_bytes());
        }
        Self {
            control: 0,
            data: 0,
            firmware,
            command: 0,
            position: 0,
            address: 0,
            selected: false,
            device: 0,
            touch_value: 0,
            touch_x: 0,
            touch_y: 0,
            touching: false,
            power: [0x0d, 0, 1, 0, 0, 0, 0, 0],
            write_latch: false,
            flash_busy: false,
        }
    }
    pub fn set_touch(&mut self, touch: Option<(u16, u16)>) {
        self.touching = touch.is_some();
        if let Some((x, y)) = touch {
            self.touch_x = (u32::from(x.min(255)) * 16).min(4095) as u16;
            self.touch_y = (u32::from(y.min(191)) * 4096 / 192).min(4095) as u16;
        }
    }
    pub fn set_control(&mut self, value: u16) {
        if value & 0x8300 != self.control & 0x8300 {
            self.deselect();
        }
        self.control = value & 0xcf03;
        if value & 0x8000 == 0 {
            self.deselect();
        }
    }
    /// Completes one serial byte; returns whether its SPI IRQ is enabled.
    pub fn transfer(&mut self, value: u8) -> bool {
        if self.control & 0x8000 == 0 {
            return false;
        }
        let device = ((self.control >> 8) & 3) as u8;
        if !self.selected || device != self.device {
            self.position = 0;
            self.address = 0;
            self.device = device;
        }
        self.selected = true;
        self.data = match device {
            0 => {
                if self.position == 0 {
                    self.command = value;
                    0
                } else if self.command & 0x80 != 0 {
                    self.power[(self.command & 7) as usize]
                } else {
                    self.power[(self.command & 7) as usize] = value;
                    0
                }
            }
            1 => self.flash(value),
            2 => {
                // A new ADC command may start before chip select is released.
                if value & 0x80 != 0 {
                    self.command = value;
                    self.touch_value = match (value >> 4) & 7 {
                        1 => {
                            if self.touching {
                                self.touch_y
                            } else {
                                0xfff
                            }
                        }
                        5 => {
                            if self.touching {
                                self.touch_x
                            } else {
                                0
                            }
                        }
                        3 => {
                            if self.touching {
                                0x180
                            } else {
                                0
                            }
                        }
                        4 => {
                            if self.touching {
                                0x600
                            } else {
                                0xfff
                            }
                        }
                        6 => 0x800, // microphone's silent mid-point
                        _ => 0x800,
                    } << 3;
                    self.position = 0;
                    0
                } else if self.position & 1 != 0 {
                    (self.touch_value >> 8) as u8
                } else {
                    self.touch_value as u8
                }
            }
            _ => 0,
        };
        self.position = self.position.wrapping_add(1);
        if self.control & 0x800 == 0 {
            self.deselect();
        }
        self.control & 0x4000 != 0
    }
    /// Chip select goes high: a flash write or erase finishes and the
    /// write-enable latch drops, as on the ST firmware chip.
    fn deselect(&mut self) {
        if self.selected && self.device == 1 {
            if self.flash_busy {
                self.write_latch = false;
            }
            self.flash_busy = false;
            if self.command == 0xd8 || self.command == 0xdb {
                // Erases start once the address is complete and CS rises.
                if self.write_latch && self.position == 4 {
                    let (size, base) = if self.command == 0xd8 {
                        (0x10000, self.address & 0x3_0000)
                    } else {
                        (0x100, self.address & 0x3_ff00)
                    };
                    let base = base as usize;
                    self.firmware[base..base + size].fill(0xff);
                }
                self.write_latch = false;
            }
        }
        self.selected = false;
    }
    /// One byte of the firmware flash protocol (ST M45PE20: 256 KiB, 256-byte
    /// pages). Writes and erases complete immediately, so WIP never reads 1.
    fn flash(&mut self, value: u8) -> u8 {
        if self.position == 0 {
            self.command = value;
            match value {
                0x06 => self.write_latch = true,
                0x04 => self.write_latch = false,
                _ => {}
            }
            return 0;
        }
        let position = self.position;
        match self.command {
            // READ and FAST READ (one dummy byte after the address).
            0x03 | 0x0b => {
                let dummy = u32::from(self.command == 0x0b);
                if position <= 3 {
                    self.address = (self.address << 8) | u32::from(value);
                    0
                } else if position < 4 + dummy {
                    0
                } else {
                    let byte = self.firmware[self.address as usize & 0x3ffff];
                    self.address = self.address.wrapping_add(1);
                    byte
                }
            }
            0x05 => u8::from(self.write_latch) << 1,
            0x9f => [0x20, 0x40, 0x12].get(position as usize - 1).copied().unwrap_or(0),
            0xab => 0x12,
            // PAGE WRITE alters only the addressed bytes, including 0-to-1 transitions.
            // PAGE PROGRAM can only clear bits.
            0x0a | 0x02 => {
                if position <= 3 {
                    self.address = (self.address << 8) | u32::from(value);
                } else if self.write_latch {
                    let page = self.address as usize & 0x3_ff00;
                    let at = page | (self.address as usize & 0xff);
                    if self.command == 0x0a {
                        self.firmware[at] = value;
                    } else {
                        self.firmware[at] &= value;
                    }
                    self.address = (self.address & !0xff) | (self.address.wrapping_add(1) & 0xff);
                    self.flash_busy = true;
                }
                0
            }
            0xd8 | 0xdb => {
                if position <= 3 {
                    self.address = (self.address << 8) | u32::from(value);
                }
                0
            }
            _ => 0,
        }
    }
}

/// The divider and the square-root unit. Writing one of their registers starts an operation
/// (and the busy bit with it); the result is computed when something reads it or the state is
/// saved, not at every byte of the 8 a game writes to a 64-bit register.
#[derive(Clone, Default)]
pub struct Maths {
    pub divcnt: u16,
    pub sqrtcnt: u16,
    pub numerator: u64,
    pub denominator: u64,
    pub quotient: u64,
    pub remainder: u64,
    pub parameter: u64,
    pub root: u32,
    pub div_ready: u64,
    pub sqrt_ready: u64,
    /// Whether `quotient` and `remainder` are not yet what the operands give.
    div_stale: bool,
    sqrt_stale: bool,
}

impl State for Maths {
    fn save(&self, out: &mut Vec<u8>) {
        let mut settled = self.clone();
        settled.settle();
        settled.divcnt.save(out);
        settled.sqrtcnt.save(out);
        settled.numerator.save(out);
        settled.denominator.save(out);
        settled.quotient.save(out);
        settled.remainder.save(out);
        settled.parameter.save(out);
        settled.root.save(out);
        settled.div_ready.save(out);
        settled.sqrt_ready.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.divcnt.load(input)?;
        self.sqrtcnt.load(input)?;
        self.numerator.load(input)?;
        self.denominator.load(input)?;
        self.quotient.load(input)?;
        self.remainder.load(input)?;
        self.parameter.load(input)?;
        self.root.load(input)?;
        self.div_ready.load(input)?;
        self.sqrt_ready.load(input)?;
        (self.div_stale, self.sqrt_stale) = (false, false);
        Ok(())
    }
}

impl Maths {
    /// A write to the divider's registers: the flags it sets are known now, the quotient and the
    /// remainder are worked out when they are read.
    pub fn divide(&mut self, now: u64) {
        let mode = self.divcnt & 3;
        self.divcnt = mode | (u16::from(self.denominator == 0) << 14);
        self.div_stale = true;
        self.div_ready = now + if mode == 0 { 36 } else { 68 };
    }

    pub fn settle_divide(&mut self) {
        if !self.div_stale {
            return;
        }
        self.div_stale = false;
        let mode = self.divcnt & 3;
        let (q, r) = if mode == 0 {
            // 32 bit by 32 bit: the host's own divide.
            let (n, d) = (self.numerator as i32, self.denominator as i32);
            let (q, r) = if d == 0 {
                (if n < 0 { 1i32 } else { -1i32 }, n)
            } else {
                (n.wrapping_div(d), n.wrapping_rem(d))
            };
            let mut q = i64::from(q);
            if d == 0 || n == i32::MIN && d == -1 {
                q ^= -1i64 << 32;
            }
            (q, i64::from(r))
        } else {
            let n = self.numerator as i64;
            let d = if mode == 2 { self.denominator as i64 } else { self.denominator as i32 as i64 };
            if d == 0 {
                (if n < 0 { 1i64 } else { -1i64 }, n)
            } else if n as i32 as i64 == n && d as i32 as i64 == d && !(n == i64::from(i32::MIN) && d == -1) {
                // Small operands (most divisions): the host's 32-bit divide, not the 64-bit routine.
                let (n, d) = (n as i32, d as i32);
                (i64::from(n / d), i64::from(n % d))
            } else {
                (n.wrapping_div(d), n.wrapping_rem(d))
            }
        };
        self.quotient = q as u64;
        self.remainder = r as u64;
    }

    /// A write to the square-root unit's registers.
    pub fn square_root(&mut self, now: u64) {
        self.sqrt_stale = true;
        self.sqrt_ready = now + 26;
    }

    pub fn settle_root(&mut self) {
        if !self.sqrt_stale {
            return;
        }
        self.sqrt_stale = false;
        self.root = if self.sqrtcnt & 1 == 0 {
            (self.parameter as u32).isqrt()
        } else {
            self.parameter.isqrt() as u32
        };
    }

    pub fn settle(&mut self) {
        self.settle_divide();
        self.settle_root();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn divided(mode: u16, n: u64, d: u64) -> (u64, u64, u16) {
        let mut m = Maths { divcnt: mode, numerator: n, denominator: d, ..Maths::default() };
        m.divide(100);
        m.settle_divide();
        (m.quotient, m.remainder, m.divcnt)
    }

    #[test]
    fn the_divider_gives_the_results_of_each_mode_and_its_edge_cases() {
        // 32 by 32: signed, truncating towards zero.
        assert_eq!(divided(0, (-7i32) as u32 as u64, 2), ((-3i64) as u64, (-1i64) as u64, 0));
        assert_eq!(divided(0, 100, (-7i32) as u32 as u64), ((-14i64) as u64, 2, 0));
        // Division by zero: the quotient is +-1 (in the 32-bit mode with the top word inverted too),
        // the remainder the numerator, and the flag is set.
        assert_eq!(divided(0, 5, 0), (0xffff_ffff_ffff_ffff ^ 0xffff_ffff_0000_0000, 5, 1 << 14));
        assert_eq!(divided(1, 5, 0), (u64::MAX, 5, 0x4001));
        assert_eq!(divided(1, (-5i64) as u64, 0), (1, (-5i64) as u64, 0x4001));
        // i32::MIN / -1 does not overflow.
        assert_eq!(divided(0, i32::MIN as u32 as u64, u64::from(u32::MAX)), (0x8000_0000, 0, 0));
        // 64 by 32 and 64 by 64.
        assert_eq!(divided(1, 0x1_0000_0000_0000, 0x10000), (0x1_0000_0000, 0, 1));
        assert_eq!(divided(2, 0x1_0000_0000_0000, 0x1_0000), (0x1_0000_0000, 0, 2));
        assert_eq!(divided(2, i64::MIN as u64, u64::MAX), (i64::MIN as u64, 0, 2));
    }

    #[test]
    fn a_result_is_worked_out_from_the_last_write_and_survives_a_save() {
        let mut m = Maths { numerator: 1000, ..Maths::default() };
        // Writing the registers a byte at a time, as the CPU's byte stores do.
        m.divide(0);
        m.denominator = 7;
        m.divide(10);
        assert!(m.div_ready == 46);
        let mut out = Vec::new();
        m.save(&mut out);
        let mut loaded = Maths::default();
        loaded.load(&mut &out[..]).unwrap();
        assert_eq!((loaded.quotient, loaded.remainder), (142, 6));
        m.settle_divide();
        assert_eq!((m.quotient, m.remainder), (142, 6));
        m.parameter = 1 << 40;
        m.sqrtcnt = 1;
        m.square_root(5);
        assert_eq!(m.sqrt_ready, 31);
        m.settle_root();
        assert_eq!(m.root, 1 << 20);
        // The 32-bit mode takes the low word only.
        m.sqrtcnt = 0;
        m.parameter = 0xffff_ffff_0000_0090;
        m.square_root(5);
        m.settle_root();
        assert_eq!(m.root, 12);
    }

    #[test]
    fn timer_reload_prescale_and_cascade() {
        let mut timer = Timer {
            reload: 0xfffe,
            ..Timer::default()
        };
        timer.write_control(0xc1);
        assert_eq!(timer.tick(127, 0, false), 0);
        assert_eq!(timer.counter, 0xffff);
        assert_eq!(timer.tick(1, 0, false), 1);
        assert_eq!(timer.counter, 0xfffe);
        timer.write_control(0xc4);
        assert_eq!(timer.tick(900, 7, true), 3);
        assert_eq!(timer.counter, 0xffff);
    }
    #[test]
    fn fifo_capacity_disabled_reads_and_errors() {
        let mut ipc = Ipc::default();
        ipc.control_write(0, 0x8004);
        ipc.control_write(1, 0x8400);
        for n in 0..17 {
            ipc.send(0, n);
        }
        assert_eq!(ipc.control_read(0) & 0x4002, 0x4002);
        assert_eq!(ipc.irqs(1), 1 << 18);
        for n in 0..16 {
            assert_eq!(ipc.receive(1), n);
        }
        assert_eq!(ipc.receive(1), 15);
        assert_ne!(ipc.control_read(1) & 0x4000, 0);
        ipc.control_write(1, 0x4000);
        ipc.send(0, 77);
        assert_eq!(ipc.receive(1), 77);
        assert_eq!(ipc.receive(1), 77); // disabled receiver must not pop
        ipc.control_write(1, 0x8000);
        assert_eq!(ipc.receive(1), 77);
        assert_eq!(ipc.irqs(0), 1 << 17);
    }
    #[test]
    fn division_overflow_and_integer_square_root() {
        let mut m = Maths {
            numerator: i32::MIN as u64,
            denominator: -1i64 as u64,
            ..Maths::default()
        };
        m.divide(0);
        m.settle_divide();
        assert_eq!(m.quotient, 0x8000_0000);
        m.numerator = 7;
        m.denominator = 0;
        m.divide(100);
        m.settle_divide();
        assert_eq!(m.quotient, 0x0000_0000_ffff_ffff);
        assert_eq!(m.remainder, 7);
        assert_eq!(m.divcnt & 0x4000, 0x4000);
        m.parameter = u64::MAX;
        m.sqrtcnt = 1;
        m.square_root(0);
        m.settle_root();
        assert_eq!(m.root, u32::MAX);
    }
    #[test]
    fn firmware_read_and_touch_serial_order() {
        let mut spi = Spi::new();
        spi.set_control(0x8900);
        for value in [3, 0, 0, 0x20, 0] {
            spi.transfer(value);
        }
        assert_eq!(spi.data, 0xc0);
        spi.transfer(0);
        assert_eq!(spi.data, 0x7f);
        spi.set_touch(Some((128, 96)));
        spi.set_control(0x8a00);
        spi.transfer(0xd0);
        spi.transfer(0);
        assert_eq!(spi.data, 0x40);
        spi.transfer(0);
        assert_eq!(spi.data, 0);
    }
    /// One firmware-flash command as the ARM7 sends it: chip select is held
    /// until the last byte. Returns every byte the chip answered.
    fn flash_command(spi: &mut Spi, bytes: &[u8]) -> Vec<u8> {
        let mut answers = Vec::new();
        for (n, &byte) in bytes.iter().enumerate() {
            spi.set_control(if n + 1 == bytes.len() { 0x8100 } else { 0x8900 });
            spi.transfer(byte);
            answers.push(spi.data);
        }
        answers
    }
    #[test]
    fn firmware_page_write_preserves_other_bytes_and_can_set_bits() {
        let mut spi = Spi::new();
        spi.firmware[0x31000..0x31100].fill(0x55);
        spi.firmware[0x31080] = 0;
        flash_command(&mut spi, &[6]);
        flash_command(&mut spi, &[0x0a, 3, 0x10, 0x80, 0xff]);
        let mut expected = [0x55; 256];
        expected[0x80] = 0xff;
        assert_eq!(&spi.firmware[0x31000..0x31100], &expected);
    }
    #[test]
    fn firmware_flash_write_enable_latch_and_status() {
        // Pokemon Black 2's ARM7 sends WREN, then RDSR, and waits for bit 1.
        let mut spi = Spi::new();
        assert_eq!(flash_command(&mut spi, &[5, 0])[1], 0);
        flash_command(&mut spi, &[6]);
        assert_eq!(flash_command(&mut spi, &[5, 0])[1], 2);
        assert_eq!(flash_command(&mut spi, &[5, 0])[1], 2, "reading keeps the latch");
        flash_command(&mut spi, &[4]);
        assert_eq!(flash_command(&mut spi, &[5, 0])[1], 0);
        assert_eq!(flash_command(&mut spi, &[0x9f, 0, 0, 0]), [0, 0x20, 0x40, 0x12]);
    }
    #[test]
    fn firmware_flash_writes_need_the_latch_and_clear_it() {
        let mut spi = Spi::new();
        let read = |spi: &mut Spi, at: u32, n: usize| {
            let mut cmd = vec![3, (at >> 16) as u8, (at >> 8) as u8, at as u8];
            cmd.extend(std::iter::repeat_n(0, n));
            flash_command(spi, &cmd)[4..].to_vec()
        };
        // Without WREN nothing is programmed.
        flash_command(&mut spi, &[0x0a, 3, 0x10, 0, 0x12, 0x34]);
        assert_eq!(read(&mut spi, 0x31000, 3), [0xff; 3]);
        // PAGE WRITE erases the page and programs the bytes sent; the latch drops.
        flash_command(&mut spi, &[6]);
        flash_command(&mut spi, &[0x0a, 3, 0x10, 0, 0x12, 0x34]);
        assert_eq!(read(&mut spi, 0x31000, 3), [0x12, 0x34, 0xff]);
        assert_eq!(flash_command(&mut spi, &[5, 0])[1], 0);
        // PAGE PROGRAM can only clear bits, and a page wraps at 256 bytes.
        flash_command(&mut spi, &[6]);
        flash_command(&mut spi, &[0x02, 3, 0x10, 0xfe, 0xaa, 0xbb, 0xcc]);
        assert_eq!(read(&mut spi, 0x310fe, 2), [0xaa, 0xbb]);
        assert_eq!(read(&mut spi, 0x31000, 2), [0xcc & 0x12, 0x34]);
        // Erases start at chip-select release: page, then 64 KiB sector.
        flash_command(&mut spi, &[6]);
        flash_command(&mut spi, &[0xdb, 3, 0x10, 0x80]);
        assert_eq!(read(&mut spi, 0x31000, 2), [0xff, 0xff]);
        assert_eq!(read(&mut spi, 0x310fe, 2), [0xff, 0xff]);
        flash_command(&mut spi, &[6]);
        flash_command(&mut spi, &[0x02, 3, 0x20, 0, 0x55]);
        flash_command(&mut spi, &[6]);
        flash_command(&mut spi, &[0xd8, 3, 0x2a, 0]);
        assert_eq!(read(&mut spi, 0x32000, 1), [0xff]);
        // Fast read has a dummy byte after the address.
        assert_eq!(flash_command(&mut spi, &[0x0b, 0, 0, 0x20, 0, 0, 0])[5..], [0xc0, 0x7f]);
    }
    #[test]
    fn firmware_contains_valid_unconfigured_connection_records() {
        // Standard CRC-16/ARC and CRC-16/MODBUS reference vectors.
        assert_eq!(crc16(0, b"123456789"), 0xbb3d);
        assert_eq!(crc16(0xffff, b"123456789"), 0x4b37);
        let mut spi = Spi::new();
        let settings =
            usize::from(u16::from_le_bytes([spi.firmware[0x20], spi.firmware[0x21]])) * 8;
        for slot in 0..3 {
            let address = settings - 0x400 + slot * 0x100;
            spi.set_control(0);
            spi.set_control(0x8900);
            for byte in [
                3,
                (address >> 16) as u8,
                (address >> 8) as u8,
                address as u8,
            ] {
                spi.transfer(byte);
            }
            let mut record = [0u8; 0x100];
            for byte in &mut record {
                spi.transfer(0);
                *byte = spi.data;
            }
            assert_eq!(
                record[0xe7], 0xff,
                "slot must not advertise a configured network"
            );
            assert_eq!(&record[0x40..0x60], &[0; 32], "no SSID is configured");
            assert_eq!(
                crc16(0, &record[..0xfe]),
                u16::from_le_bytes([record[0xfe], record[0xff]])
            );
        }
    }
}
