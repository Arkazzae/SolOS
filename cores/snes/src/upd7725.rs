//! NEC µPD77C25, the DSP-1/1A/1B/2/3/4 of SNES cartridges (fullsnes, SNES
//! Cart DSP-n): 24-bit instructions from a 2048-word program ROM, a 1024-word
//! data ROM, 256 words of RAM, two 16-bit accumulators with S1/S0/C/Z/OV1/OV0
//! flags, the K×L×2 product after every instruction, and the DR/SR ports the
//! S-CPU talks to. The ROMs are the chip's firmware, which cartridge images do
//! not hold: the host supplies them. One instruction a cycle at 7.6 MHz (the
//! boards' oscillator, as bsnes has it); the S-CPU waits on SR's RQM, so the
//! exact speed matters little.

use savestate::state;

const CLOCK_HZ: u64 = 7_600_000;

/// SR bits.
const RQM: u16 = 0x8000;
const DRS: u16 = 0x1000;
const DRC: u16 = 0x0400;
/// SR bits the program cannot write: RQM, DRS and the unused 6-2.
const SR_FIXED: u16 = 0x907c;

/// An accumulator's flags.
const OV0: u8 = 1;
const OV1: u8 = 2;
const Z: u8 = 4;
const C: u8 = 8;
const S0: u8 = 16;
const S1: u8 = 32;

#[derive(Clone)]
pub(crate) struct Upd7725 {
    /// The firmware, not saved: the host gives it again with the cartridge.
    program: Box<[u32; 2048]>,
    data: Box<[u16; 1024]>,
    pc: u16,
    stack: [u16; 4],
    sp: u8,
    rp: u16,
    dp: u8,
    a: u16,
    b: u16,
    flags: [u8; 2],
    k: u16,
    l: u16,
    m: u16,
    n: u16,
    tr: u16,
    trb: u16,
    sr: u16,
    dr: u16,
    si: u16,
    so: u16,
    ram: [u16; 256],
    /// Master clocks reached; the cycles they are worth come from `cycles`
    /// and the remainder, as the Cx4 keeps them.
    clocks: u64,
    cycles: u64,
    remainder: u64,
    master_hz: u64,
}

state!(Upd7725 {
    pc,
    stack,
    sp,
    rp,
    dp,
    a,
    b,
    flags,
    k,
    l,
    m,
    n,
    tr,
    trb,
    sr,
    dr,
    si,
    so,
    ram,
    clocks,
    cycles,
    remainder
});

/// Firmware dumps: 8 KiB of program then data ROM, little- or big-endian (the
/// older dumps), or 10 KiB with each opcode padded to 32 bits (the oldest).
/// Every original ROM has "JRQM $" in its first four opcodes, which tells the
/// byte order (fullsnes).
pub(crate) type Firmware = (Box<[u32; 2048]>, Box<[u16; 1024]>);

pub(crate) fn parse_firmware(image: &[u8]) -> Option<Firmware> {
    let (step, data_at) = match image.len() {
        8192 => (3, 6144),
        10240 => (4, 8192),
        _ => return None,
    };
    let be = (0..4).any(|n| {
        let at = n * step;
        image[at] == 0x97 && image[at + 1] == 0xc0 && image[at + 2] == (n * 4) as u8
    });
    let mut program = Box::new([0u32; 2048]);
    for (i, word) in program.iter_mut().enumerate() {
        let b = &image[i * step..i * step + 3];
        *word = if be {
            u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2])
        } else {
            u32::from(b[2]) << 16 | u32::from(b[1]) << 8 | u32::from(b[0])
        };
    }
    let mut data = Box::new([0u16; 1024]);
    for (i, word) in data.iter_mut().enumerate() {
        let b = &image[data_at + i * 2..data_at + i * 2 + 2];
        *word = if be { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) };
    }
    Some((program, data))
}

impl Upd7725 {
    pub fn new(program: Box<[u32; 2048]>, data: Box<[u16; 1024]>, pal: bool) -> Self {
        Self {
            program,
            data,
            pc: 0,
            stack: [0; 4],
            sp: 0,
            rp: 0x3ff,
            dp: 0,
            a: 0,
            b: 0,
            flags: [0; 2],
            k: 0,
            l: 0,
            m: 0,
            n: 0,
            tr: 0,
            trb: 0,
            sr: 0,
            dr: 0,
            si: 0,
            so: 0,
            ram: [0; 256],
            clocks: 0,
            cycles: 0,
            remainder: 0,
            master_hz: if pal { 21_281_370 } else { 21_477_272 },
        }
    }

    pub fn valid_state(&self) -> bool {
        self.pc < 2048
            && self.rp < 1024
            && self.sp < 4
            && self.stack.iter().all(|&s| s < 2048)
            && self.flags.iter().all(|&f| f < 64)
            && self.remainder < self.master_hz
    }

    /// The cycles worth of the master clocks from `clocks` to `target`.
    fn cycles_to(&mut self, target: u64) -> u64 {
        let d = target - self.clocks;
        let x = d % self.master_hz * CLOCK_HZ + self.remainder;
        self.remainder = x % self.master_hz;
        self.clocks = target;
        d / self.master_hz * CLOCK_HZ + x / self.master_hz
    }

    /// Runs to master clock `target`. A conditional jump to itself that is
    /// taken waits on something only the S-CPU can change (RQM, the usual
    /// wait), so the rest of the time passes at once.
    pub fn run_until(&mut self, target: u64) {
        if target <= self.clocks {
            return;
        }
        let end = self.cycles + self.cycles_to(target);
        while self.cycles < end {
            let pc = self.pc;
            self.execute();
            self.cycles += 1;
            if self.pc == pc && self.program[usize::from(pc)] >> 22 == 2 {
                self.cycles = end;
            }
        }
    }

    fn push(&mut self) {
        self.stack[usize::from(self.sp)] = self.pc;
        self.sp = (self.sp + 1) & 3;
    }

    fn pull(&mut self) {
        self.sp = (self.sp + 3) & 3;
        self.pc = self.stack[usize::from(self.sp)];
    }

    fn execute(&mut self) {
        let op = self.program[usize::from(self.pc)];
        self.pc = (self.pc + 1) & 0x7ff;
        match op >> 22 {
            0 => self.alu(op),
            1 => {
                self.alu(op);
                self.pull();
            }
            2 => self.jump(op),
            _ => self.store((op >> 6) as u16, op & 15),
        }
        // The multiplier works on K and L after every instruction.
        let product = i32::from(self.k as i16) * i32::from(self.l as i16);
        self.m = (product >> 15) as u16;
        self.n = (product << 1) as u16;
    }

    fn source(&mut self, src: u32) -> u16 {
        match src {
            0 => self.trb,
            1 => self.a,
            2 => self.b,
            3 => self.tr,
            4 => u16::from(self.dp),
            5 => self.rp,
            6 => self.data[usize::from(self.rp)],
            // 8000h less SA1: saturation after an overflow.
            7 => 0x8000 - u16::from(self.flags[0] & S1 != 0),
            8 => {
                self.sr |= RQM;
                self.dr
            }
            9 => self.dr,
            10 => self.sr,
            11 | 12 => self.si,
            13 => self.k,
            14 => self.l,
            _ => self.ram[usize::from(self.dp)],
        }
    }

    fn store(&mut self, value: u16, dst: u32) {
        match dst {
            1 => self.a = value,
            2 => self.b = value,
            3 => self.tr = value,
            4 => self.dp = value as u8,
            5 => self.rp = value & 0x3ff,
            6 => {
                self.dr = value;
                self.sr |= RQM;
            }
            7 => self.sr = self.sr & SR_FIXED | value & !SR_FIXED,
            8 | 9 => self.so = value,
            10 => self.k = value,
            11 => {
                self.k = value;
                self.l = self.data[usize::from(self.rp)];
            }
            12 => {
                self.l = value;
                self.k = self.ram[usize::from(self.dp | 0x40)];
            }
            13 => self.l = value,
            14 => self.trb = value,
            15 => self.ram[usize::from(self.dp)] = value,
            _ => {}
        }
    }

    fn alu(&mut self, op: u32) {
        let src = op >> 4 & 15;
        let dst = op & 15;
        let idb = self.source(src);
        let kind = op >> 16 & 15;
        if kind != 0 {
            let p = match op >> 20 & 3 {
                0 => self.ram[usize::from(self.dp)],
                1 => idb,
                2 => self.m,
                _ => self.n,
            };
            let which = (op >> 15 & 1) as usize;
            let q = if which == 0 { self.a } else { self.b };
            let carry_in = u32::from(self.flags[which ^ 1] & C != 0);
            let mut flags = self.flags[which];
            let (r, carry, overflow) = match kind {
                1 => (q | p, false, false),
                2 => (q & p, false, false),
                3 => (q ^ p, false, false),
                4 | 6 | 8 => {
                    let (p, cin) = if kind == 8 { (1, 0) } else { (p, if kind == 6 { carry_in } else { 0 }) };
                    let r = u32::from(q).wrapping_sub(u32::from(p) + cin);
                    (r as u16, r > 0xffff, (q ^ p) & (q ^ r as u16) & 0x8000 != 0)
                }
                5 | 7 | 9 => {
                    let (p, cin) = if kind == 9 { (1, 0) } else { (p, if kind == 7 { carry_in } else { 0 }) };
                    let r = u32::from(q) + u32::from(p) + cin;
                    (r as u16, r > 0xffff, !(q ^ p) & (q ^ r as u16) & 0x8000 != 0)
                }
                10 => (!q, false, false),
                11 => (q >> 1 | q & 0x8000, q & 1 != 0, false),
                12 => (q << 1 | carry_in as u16, q & 0x8000 != 0, false),
                13 => (q << 2 | 3, false, false),
                14 => (q << 4 | 15, false, false),
                _ => (q.rotate_left(8), false, false),
            };
            let sign = if r & 0x8000 != 0 { S0 } else { 0 };
            flags = flags & !(S0 | Z | C) | sign | if r == 0 { Z } else { 0 } | if carry { C } else { 0 };
            if (4..=9).contains(&kind) {
                // An overflow sets S1 to the sign and counts in OV1; no
                // overflow leaves both (fullsnes).
                flags &= !OV0;
                if overflow {
                    flags = (flags & !S1 | if sign != 0 { S1 } else { 0 } | OV0) ^ OV1;
                }
            } else {
                flags = flags & !(S1 | OV0 | OV1) | if sign != 0 { S1 } else { 0 };
            }
            self.flags[which] = flags;
            if which == 0 {
                self.a = r;
            } else {
                self.b = r;
            }
        }
        self.store(idb, dst);
        if dst != 4 {
            let low = self.dp & 15;
            let low = match op >> 13 & 3 {
                1 => (low + 1) & 15,
                2 => low.wrapping_sub(1) & 15,
                3 => 0,
                _ => low,
            };
            self.dp = (self.dp & 0xf0 | low) ^ ((op >> 9 & 15) as u8) << 4;
        }
        if op & 0x100 != 0 && dst != 5 {
            self.rp = self.rp.wrapping_sub(1) & 0x3ff;
        }
    }

    fn jump(&mut self, op: u32) {
        let target = (op >> 2 & 0x7ff) as u16;
        let brch = op >> 13 & 0x1ff;
        let flag = |f: u8, which: usize| self.flags[which] & f != 0;
        let take = match brch {
            0x100 => true,
            0x140 => {
                self.push();
                true
            }
            0x080 => !flag(C, 0),
            0x082 => flag(C, 0),
            0x084 => !flag(C, 1),
            0x086 => flag(C, 1),
            0x088 => !flag(Z, 0),
            0x08a => flag(Z, 0),
            0x08c => !flag(Z, 1),
            0x08e => flag(Z, 1),
            0x090 => !flag(OV0, 0),
            0x092 => flag(OV0, 0),
            0x094 => !flag(OV0, 1),
            0x096 => flag(OV0, 1),
            0x098 => !flag(OV1, 0),
            0x09a => flag(OV1, 0),
            0x09c => !flag(OV1, 1),
            0x09e => flag(OV1, 1),
            0x0a0 => !flag(S0, 0),
            0x0a2 => flag(S0, 0),
            0x0a4 => !flag(S0, 1),
            0x0a6 => flag(S0, 1),
            0x0a8 => !flag(S1, 0),
            0x0aa => flag(S1, 0),
            0x0ac => !flag(S1, 1),
            0x0ae => flag(S1, 1),
            0x0b0 => self.dp & 15 == 0,
            0x0b1 => self.dp & 15 != 0,
            0x0b2 => self.dp & 15 == 15,
            0x0b3 => self.dp & 15 != 15,
            // The serial ports are not wired: no acknowledge ever comes.
            0x0b4 | 0x0b8 => true,
            0x0bc => self.sr & RQM == 0,
            0x0be => self.sr & RQM != 0,
            _ => false,
        };
        if take {
            self.pc = target;
        }
    }

    /// SR's upper byte, for the S-CPU.
    pub fn read_status(&self) -> u8 {
        (self.sr >> 8) as u8
    }

    /// DR, a byte at a time: in 16-bit mode (DRC clear) the low byte first,
    /// and RQM clears once the whole word has been taken.
    pub fn read_data(&mut self) -> u8 {
        if self.sr & DRC != 0 {
            self.sr &= !RQM;
            return self.dr as u8;
        }
        if self.sr & DRS == 0 {
            self.sr |= DRS;
            self.dr as u8
        } else {
            self.sr &= !(RQM | DRS);
            (self.dr >> 8) as u8
        }
    }

    /// DR's next byte without taking it.
    pub fn peek_data(&self) -> u8 {
        if self.sr & (DRC | DRS) == DRS { (self.dr >> 8) as u8 } else { self.dr as u8 }
    }

    pub fn write_data(&mut self, value: u8) {
        if self.sr & DRC != 0 {
            self.sr &= !RQM;
            self.dr = self.dr & 0xff00 | u16::from(value);
        } else if self.sr & DRS == 0 {
            self.sr |= DRS;
            self.dr = self.dr & 0xff00 | u16::from(value);
        } else {
            self.sr &= !(RQM | DRS);
            self.dr = self.dr & 0xff | u16::from(value) << 8;
        }
    }
}

#[cfg(test)]
#[path = "upd7725_tests.rs"]
mod tests;
