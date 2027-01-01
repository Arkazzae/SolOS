//! The System Manager and Peripheral Control: the small microcontroller that switches the slave CPU, the sound CPU and
//! the CD drive on and off, keeps the real-time clock and the system settings, and reads the pads.
//!
//! Its registers are single bytes on the odd addresses of `0x00100000` (`IREG0-6` and `OREG0-31`, the command
//! register, status and flag, and the two I/O ports). A command is written to `COMREG` after its arguments; the SMPC
//! takes a while over it, raises the System Manager interrupt and leaves the results in the `OREG`s.
//!
//! `INTBACK` is the one games use every frame: it returns the status block (clock, area, settings) and the pad data,
//! in as many 32-byte blocks as it takes, the host asking for each next block by writing `IREG0`.
use savestate::state;

/// Host-facing pad buttons (a set bit is pressed).
pub mod pad {
    pub const UP: u16 = 1 << 0;
    pub const DOWN: u16 = 1 << 1;
    pub const LEFT: u16 = 1 << 2;
    pub const RIGHT: u16 = 1 << 3;
    pub const A: u16 = 1 << 4;
    pub const B: u16 = 1 << 5;
    pub const C: u16 = 1 << 6;
    pub const X: u16 = 1 << 7;
    pub const Y: u16 = 1 << 8;
    pub const Z: u16 = 1 << 9;
    pub const L: u16 = 1 << 10;
    pub const R: u16 = 1 << 11;
    pub const START: u16 = 1 << 12;
}

/// What a finished command asks of the rest of the machine.
pub const FX_INTERRUPT: u32 = 1;
pub const FX_SLAVE_ON: u32 = 1 << 1;
pub const FX_SLAVE_OFF: u32 = 1 << 2;
pub const FX_SOUND_ON: u32 = 1 << 3;
pub const FX_SOUND_OFF: u32 = 1 << 4;
pub const FX_CD_ON: u32 = 1 << 5;
pub const FX_CD_OFF: u32 = 1 << 6;
pub const FX_SYSTEM_RESET: u32 = 1 << 7;
pub const FX_CLOCK_CHANGE: u32 = 1 << 8;
pub const FX_NMI: u32 = 1 << 9;

/// Cycles a command takes at the 28.6 MHz clock (the manual's microseconds, roughly).
const SIMPLE_CYCLES: u32 = 1_000;
const INTBACK_CYCLES: u32 = 6_000;

#[derive(Clone)]
pub struct Smpc {
    ireg: [u8; 7],
    oreg: [u8; 32],
    comreg: u8,
    sr: u8,
    sf: u8,
    pdr: [u8; 2],
    ddr: [u8; 2],
    iosel: u8,
    exle: u8,
    /// The running command and the cycles left on it.
    busy: Option<(u8, u32)>,
    /// An INTBACK waits for the host to ask for its next block.
    waiting: bool,
    /// The running INTBACK command is delivering a further block, not starting.
    continuing: bool,
    /// What the INTBACK still has to deliver: the status block, then the pad data.
    want_status: bool,
    want_pads: bool,
    /// The pad data the INTBACK is delivering, and how much of it has gone.
    pad_data: PadBytes,
    pad_sent: usize,
    /// Effects of finished commands, for the machine to take.
    pub effects: u32,
    pub smem: [u8; 4],
    /// The clock, in BCD as the OREGs show it: year (4 digits), weekday and month, day, hour, minute, second.
    pub rtc: [u8; 7],
    rtc_cycles: u32,
    /// The area code the console reports.
    pub area: u8,
    pub dot352: bool,
    pub reset_enabled: bool,
    pub pads: [u16; 2],
    /// Writes to the command and argument registers, when the host wants them.
    pub log: Option<Vec<String>>,
}

/// The INTBACK's pad bytes change in length, which the state crate's `Vec<u8>` (fixed memory) does not allow.
#[derive(Default, Clone)]
struct PadBytes(Vec<u8>);

impl std::ops::Deref for PadBytes {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl std::ops::DerefMut for PadBytes {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.0
    }
}

impl savestate::State for PadBytes {
    fn save(&self, out: &mut Vec<u8>) {
        (self.0.len() as u32).save(out);
        out.extend_from_slice(&self.0);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        let mut len = 0u32;
        len.load(input)?;
        if len > 64 {
            return Err(savestate::BadState);
        }
        self.0 = savestate::take(input, len as usize)?.to_vec();
        Ok(())
    }
}

state!(Smpc {
    ireg, oreg, comreg, sr, sf, pdr, ddr, iosel, exle, busy, waiting, continuing, want_status, want_pads, pad_data, pad_sent,
    effects, smem, rtc, rtc_cycles, area, dot352, reset_enabled, pads
});

impl Default for Smpc {
    fn default() -> Self {
        Self::new()
    }
}

fn bcd(n: u32) -> u8 {
    ((n / 10) << 4 | (n % 10)) as u8
}

fn unbcd(b: u8) -> u32 {
    u32::from(b >> 4) * 10 + u32::from(b & 15)
}

impl Smpc {
    pub fn new() -> Self {
        Self {
            ireg: [0; 7],
            oreg: [0; 32],
            comreg: 0,
            sr: 0,
            sf: 0,
            pdr: [0; 2],
            ddr: [0; 2],
            iosel: 0,
            exle: 0,
            busy: None,
            waiting: false,
            continuing: false,
            want_status: false,
            want_pads: false,
            pad_data: PadBytes::default(),
            pad_sent: 0,
            effects: 0,
            smem: [0; 4],
            rtc: [0x20, 0x00, 0x61, 0x01, 0x00, 0x00, 0x00], // Saturday, 1 January 2000
            rtc_cycles: 0,
            area: 4,
            dot352: false,
            reset_enabled: true,
            pads: [0; 2],
            log: None,
        }
    }

    // ---- registers ------------------------------------------------------------------------------------------

    /// A byte read at register index `reg` (the odd address's bits 6-1).
    pub fn read(&mut self, reg: u32) -> u8 {
        match reg {
            16..=47 => self.oreg[reg as usize - 16],
            48 => self.sr,
            49 => self.sf,
            58 | 59 => self.port_read(reg as usize - 58),
            60 | 61 => self.ddr[reg as usize - 60],
            62 => self.iosel,
            63 => self.exle,
            _ => 0,
        }
    }

    pub fn write(&mut self, reg: u32, v: u8) {
        if let Some(log) = self.log.as_mut()
            && (reg <= 6 || reg == 15 || reg == 49)
            && log.len() < 400
        {
            log.push(format!("reg {reg} <- {v:02x}"));
        }
        match reg {
            0 => {
                self.ireg[0] = v;
                if self.waiting {
                    self.continue_intback(v);
                }
            }
            1..=6 => self.ireg[reg as usize] = v,
            15 => {
                self.comreg = v;
                self.start(v);
            }
            49 => self.sf = v & 1,
            58 | 59 => self.pdr[reg as usize - 58] = v,
            60 | 61 => self.ddr[reg as usize - 60] = v,
            62 => self.iosel = v & 3,
            63 => self.exle = v & 3,
            _ => {}
        }
    }

    // ---- the I/O ports --------------------------------------------------------------------------------------

    /// A port read in direct mode: what the CPU drives on the pins it owns, and the pad's answer on the others. A
    /// digital pad shows its buttons four at a time, selected by TH (bit 6) and TR (bit 5).
    fn port_read(&self, port: usize) -> u8 {
        let driven = self.pdr[port] & self.ddr[port];
        if self.iosel >> port & 1 == 0 {
            return driven | (!self.ddr[port] & 0x7f);
        }
        let b = self.pads[port];
        let bit = |m: u16| u8::from(b & m == 0);
        let data = match (self.pdr[port] >> 6 & 1, self.pdr[port] >> 5 & 1) {
            (1, 1) => 0b0111 | bit(pad::L) << 3,
            (1, 0) => bit(pad::R) << 3 | bit(pad::X) << 2 | bit(pad::Y) << 1 | bit(pad::Z),
            (0, 1) => bit(pad::RIGHT) << 3 | bit(pad::LEFT) << 2 | bit(pad::DOWN) << 1 | bit(pad::UP),
            _ => bit(pad::START) << 3 | bit(pad::A) << 2 | bit(pad::C) << 1 | bit(pad::B),
        };
        // TL (bit 4) is high, which tells a digital pad from the other devices.
        driven | (!self.ddr[port] & 0x10) | data
    }

    /// The two bytes a digital pad reports in INTBACK: a pressed button is a 0 bit.
    fn pad_bytes(b: u16) -> [u8; 2] {
        let bit = |m: u16, at: u32| u8::from(b & m == 0) << at;
        [
            bit(pad::RIGHT, 7) | bit(pad::LEFT, 6) | bit(pad::DOWN, 5) | bit(pad::UP, 4) | bit(pad::START, 3)
                | bit(pad::A, 2) | bit(pad::C, 1) | bit(pad::B, 0),
            bit(pad::R, 7) | bit(pad::X, 6) | bit(pad::Y, 5) | bit(pad::Z, 4) | bit(pad::L, 3) | 0x07,
        ]
    }

    // ---- commands -------------------------------------------------------------------------------------------

    fn start(&mut self, cmd: u8) {
        self.sf = 1;
        let cycles = match cmd {
            0x10 => INTBACK_CYCLES,
            _ => SIMPLE_CYCLES,
        };
        self.busy = Some((cmd, cycles));
    }

    /// Time passes; a finished command takes effect.
    pub fn tick(&mut self, cycles: u32) {
        self.rtc_cycles += cycles;
        while self.rtc_cycles >= 28_636_360 {
            self.rtc_cycles -= 28_636_360;
            self.rtc_second();
        }
        if let Some((cmd, left)) = self.busy {
            if left > cycles {
                self.busy = Some((cmd, left - cycles));
            } else {
                self.busy = None;
                self.finish(cmd);
            }
        }
    }

    fn finish(&mut self, cmd: u8) {
        match cmd {
            0x00 => {} // MSHON
            0x02 => self.effects |= FX_SLAVE_ON,
            0x03 => self.effects |= FX_SLAVE_OFF,
            0x06 => self.effects |= FX_SOUND_ON,
            0x07 => self.effects |= FX_SOUND_OFF,
            0x08 => self.effects |= FX_CD_ON,
            0x09 => self.effects |= FX_CD_OFF,
            0x0d => self.effects |= FX_SYSTEM_RESET,
            0x0e | 0x0f => {
                self.dot352 = cmd == 0x0e;
                self.effects |= FX_CLOCK_CHANGE;
            }
            0x10 => {
                if std::mem::take(&mut self.continuing) {
                    return self.deliver();
                }
                return self.intback_first();
            }
            0x16 => {
                self.rtc.copy_from_slice(&self.ireg);
            }
            0x17 => {
                self.smem.copy_from_slice(&self.ireg[..4]);
            }
            0x18 => self.effects |= FX_NMI,
            0x19 => self.reset_enabled = true,
            0x1a => self.reset_enabled = false,
            _ => {}
        }
        self.oreg[31] = cmd;
        self.sf = 0;
        self.effects |= FX_INTERRUPT;
    }

    // ---- INTBACK --------------------------------------------------------------------------------------------

    fn intback_first(&mut self) {
        self.want_status = self.ireg[0] & 1 != 0;
        self.want_pads = self.ireg[1] & 8 != 0;
        // The pad data of both ports, as 255-byte mode delivers it: each port a status byte (0xF0 | devices)
        // and, for a pad, its id byte (type 0, two data bytes) and the data.
        self.pad_data.clear();
        self.pad_sent = 0;
        for port in 0..2 {
            let mode = (self.ireg[1] >> (4 + 2 * port)) & 3;
            if mode == 3 {
                continue; // the port is not accessed
            }
            self.pad_data.push(0xf1);
            self.pad_data.push(0x02);
            self.pad_data.extend_from_slice(&Self::pad_bytes(self.pads[port]));
        }
        self.deliver();
    }

    fn continue_intback(&mut self, ireg0: u8) {
        self.waiting = false;
        if ireg0 & 0x40 != 0 {
            // BREAK: the INTBACK ends here.
            self.want_status = false;
            self.want_pads = false;
            self.sf = 0;
            return;
        }
        self.sf = 1;
        self.busy = Some((0x10, INTBACK_CYCLES));
        self.continuing = true;
    }

    /// Puts the next block of an INTBACK in the OREGs and raises the interrupt.
    fn deliver(&mut self) {
        if self.want_status {
            self.want_status = false;
            self.oreg = [0; 32];
            self.oreg[0] = 0x80; // the clock has been set
            self.oreg[1..8].copy_from_slice(&self.rtc);
            self.oreg[8] = 0xff; // no cartridge
            self.oreg[9] = self.area;
            self.oreg[10] = 0x34 | u8::from(self.dot352) << 6;
            self.oreg[11] = 0;
            self.oreg[12..16].copy_from_slice(&self.smem);
            self.oreg[31] = 0x10;
            self.sr = 0x4f | if self.want_pads { 0x20 } else { 0 };
            if self.want_pads {
                self.waiting = true;
            } else {
                self.sf = 0;
            }
        } else if self.want_pads {
            let first = self.pad_sent == 0;
            let n = (self.pad_data.len() - self.pad_sent).min(32);
            self.oreg = [0; 32];
            self.oreg[..n].copy_from_slice(&self.pad_data[self.pad_sent..self.pad_sent + n]);
            self.pad_sent += n;
            let more = self.pad_sent < self.pad_data.len();
            self.sr = 0x80 | if first { 0x40 } else { 0 } | if more { 0x20 } else { 0 };
            if more {
                self.waiting = true;
            } else {
                self.want_pads = false;
                self.sf = 0;
            }
        }
        self.effects |= FX_INTERRUPT;
    }

    // ---- the clock ------------------------------------------------------------------------------------------

    fn rtc_second(&mut self) {
        let r = &mut self.rtc;
        let (mut y, mo_wd, mut d, mut h, mut mi, mut s) =
            (unbcd(r[0]) * 100 + unbcd(r[1]), r[2], unbcd(r[3]), unbcd(r[4]), unbcd(r[5]), unbcd(r[6]));
        let mut month = u32::from(mo_wd & 15);
        let mut wd = u32::from(mo_wd >> 4);
        s += 1;
        if s == 60 {
            s = 0;
            mi += 1;
        }
        if mi == 60 {
            mi = 0;
            h += 1;
        }
        if h == 24 {
            h = 0;
            d += 1;
            wd = (wd + 1) % 7;
        }
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let dim = match month {
            2 => 28 + u32::from(leap),
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if d > dim {
            d = 1;
            month += 1;
        }
        if month > 12 {
            month = 1;
            y += 1;
        }
        *r = [bcd(y / 100), bcd(y % 100), (wd << 4 | month) as u8, bcd(d), bcd(h), bcd(mi), bcd(s)];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_taken_with_pad_data_pending_loads_back() {
        let mut a = Smpc::new();
        a.pad_data.extend_from_slice(&[1, 2, 3, 4, 5]);
        a.pad_sent = 2;
        let mut out = Vec::new();
        savestate::State::save(&a, &mut out);
        let mut b = Smpc::new();
        savestate::State::load(&mut b, &mut &out[..]).unwrap();
        assert_eq!(&b.pad_data[..], &[1, 2, 3, 4, 5]);
        assert_eq!(b.pad_sent, 2);
    }

    fn command(s: &mut Smpc, cmd: u8, iregs: &[u8]) {
        s.write(49, 1);
        for (i, v) in iregs.iter().enumerate() {
            s.write(i as u32, *v);
        }
        s.write(15, cmd);
    }

    fn finish(s: &mut Smpc) {
        s.tick(10_000);
    }

    #[test]
    fn a_simple_command_takes_time_then_raises_the_interrupt_and_clears_sf() {
        let mut s = Smpc::new();
        command(&mut s, 0x02, &[]); // SSHON
        assert_eq!(s.read(49), 1);
        s.tick(500);
        assert_eq!(s.effects, 0);
        s.tick(600);
        assert_eq!(s.effects, FX_INTERRUPT | FX_SLAVE_ON);
        assert_eq!(s.read(49), 0);
        assert_eq!(s.read(16 + 31), 0x02, "OREG31 echoes the command");
    }

    #[test]
    fn settime_and_setsmem_are_read_back_by_the_status_intback() {
        let mut s = Smpc::new();
        command(&mut s, 0x16, &[0x20, 0x26, 0x31, 0x09, 0x13, 0x45, 0x59]);
        finish(&mut s);
        command(&mut s, 0x17, &[1, 2, 3, 4]);
        finish(&mut s);
        s.effects = 0;
        command(&mut s, 0x10, &[0x01, 0x00, 0xf0]);
        finish(&mut s);
        assert_eq!(s.effects, FX_INTERRUPT);
        let oreg = |s: &mut Smpc, n: u32| s.read(16 + n);
        assert_eq!(oreg(&mut s, 1), 0x20);
        assert_eq!(oreg(&mut s, 2), 0x26);
        assert_eq!(oreg(&mut s, 3), 0x31, "weekday 3, month 1");
        assert_eq!(oreg(&mut s, 4), 0x09);
        assert_eq!(oreg(&mut s, 7), 0x59);
        assert_eq!(oreg(&mut s, 9), 4, "area code");
        assert_eq!(
            [oreg(&mut s, 12), oreg(&mut s, 13), oreg(&mut s, 14), oreg(&mut s, 15)],
            [1, 2, 3, 4]
        );
        assert_eq!(s.read(48) & 0x20, 0, "no pad data follows");
        assert_eq!(s.read(49), 0);
    }

    #[test]
    fn intback_with_pads_delivers_the_status_then_the_pad_data_on_continue() {
        let mut s = Smpc::new();
        s.pads[0] = pad::START | pad::A | pad::R;
        // status and peripheral data, both ports in 255-byte mode, time optimised
        command(&mut s, 0x10, &[0x01, 0x10 | 0x40 | 0x08 | 0x02, 0xf0]);
        finish(&mut s);
        s.effects = 0;
        assert_eq!(s.read(48) & 0x20, 0x20, "peripheral data remains");
        assert_eq!(s.read(49), 1, "still busy until the data is fetched");
        // CONTINUE
        s.write(0, 0x80);
        finish(&mut s);
        assert_eq!(s.effects, FX_INTERRUPT);
        assert_eq!(s.read(48) & 0xe0, 0xc0, "first peripheral data, nothing remains");
        // port 1: one device, a digital pad (id 0x02), buttons active low
        assert_eq!(s.read(16), 0xf1);
        assert_eq!(s.read(17), 0x02);
        assert_eq!(s.read(18), 0xf3, "Start and A");
        assert_eq!(s.read(19), 0x7f, "R");
        // port 2 follows
        assert_eq!(s.read(20), 0xf1);
        assert_eq!(s.read(22), 0xff);
        assert_eq!(s.read(49), 0);
    }

    #[test]
    fn a_break_ends_the_intback() {
        let mut s = Smpc::new();
        command(&mut s, 0x10, &[0x01, 0x08, 0xf0]);
        finish(&mut s);
        s.effects = 0;
        s.write(0, 0x40);
        finish(&mut s);
        assert_eq!(s.effects, 0);
        assert_eq!(s.read(49), 0);
    }

    #[test]
    fn the_clock_counts_seconds_and_rolls_over() {
        let mut s = Smpc::new();
        s.rtc = [0x20, 0x24, 0x22, 0x28, 0x23, 0x59, 0x59]; // Tuesday 28 February 2024 23:59:59
        s.tick(28_636_360);
        assert_eq!(s.rtc, [0x20, 0x24, 0x32, 0x29, 0x00, 0x00, 0x00], "2024 is a leap year");
        for _ in 0..24 * 3600 {
            s.tick(28_636_360);
        }
        assert_eq!(s.rtc[2] & 15, 3);
        assert_eq!(s.rtc[3], 0x01);
    }

    #[test]
    fn a_digital_pad_in_direct_mode_answers_by_th_and_tr() {
        let mut s = Smpc::new();
        s.pads[0] = pad::UP | pad::B | pad::L;
        s.write(62, 1); // port 1 under the CPU's control
        s.write(60, 0x60); // TH and TR are outputs
        s.write(58, 0x20); // TH = 0, TR = 1: the directions
        assert_eq!(s.read(58) & 0x0f, 0b1110, "Up pressed");
        s.write(58, 0x00); // TH = 0, TR = 0: Start, A, C, B
        assert_eq!(s.read(58) & 0x0f, 0b1110, "B pressed");
        s.write(58, 0x60); // TH = 1, TR = 1: L
        assert_eq!(s.read(58) & 0x0f, 0b0111, "L pressed");
    }
}
