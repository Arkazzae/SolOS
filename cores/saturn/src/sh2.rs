//! Hitachi SH-2 (SH7604), the Saturn's two main processors (master and slave). An interpreter of the
//! instruction set with delayed branches, exceptions and interrupts; the registers belong to the core and the
//! address map, the on-chip modules (cache control, DIVU, DMAC, FRT, WDT, SCI, INTC) and the bus timing to
//! whatever implements [`Bus`].
//!
//! The Saturn's SH-2s are big-endian; the core only moves values, so the bus decides the byte order.
//! [`Sh2::step`] runs one instruction, with its delay slot when it is a delayed branch (an interrupt is not
//! taken between the two anyway), and returns the cycles the instruction takes without the bus's waits; the
//! bus adds its own. The cycle counts are the manual's for a cache hit and a fast bus.
//!
//! Exceptions are as the manual has them for the cases games meet (a trap, an interrupt, an illegal or a
//! slot-illegal instruction, an address error); the PC they stack for the two kinds of illegal instruction and
//! for an address error is the instruction's own address, which no suite checks, as the reference runs the
//! SH-4's exceptions.
use savestate::state;

/// SR bits.
pub const SR_T: u32 = 1;
pub const SR_S: u32 = 1 << 1;
pub const SR_I_SHIFT: u32 = 4;
pub const SR_I: u32 = 0xf << SR_I_SHIFT;
pub const SR_Q: u32 = 1 << 8;
pub const SR_M: u32 = 1 << 9;
/// The bits of SR that exist.
pub const SR_MASK: u32 = 0x3f3;

/// Exception vectors.
pub const VECTOR_RESET: u32 = 0;
pub const VECTOR_ILLEGAL: u32 = 4;
pub const VECTOR_SLOT_ILLEGAL: u32 = 6;
pub const VECTOR_CPU_ADDRESS_ERROR: u32 = 9;
pub const VECTOR_NMI: u32 = 11;

/// What the SH-2 reaches. Values, not bytes: a bus that is big-endian composes them its own way.
pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, value: u8);
    fn write16(&mut self, addr: u32, value: u16);
    fn write32(&mut self, addr: u32, value: u32);
    /// An instruction fetch.
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }
}

/// A misaligned word or long access: the CPU address error.
struct Fault;

#[derive(Clone)]
pub struct Sh2 {
    pub r: [u32; 16],
    pub pc: u32,
    pub pr: u32,
    pub sr: u32,
    pub gbr: u32,
    pub vbr: u32,
    pub mach: u32,
    pub macl: u32,
    /// After SLEEP, until an interrupt.
    pub sleeping: bool,
    /// An interrupt may not be taken before the next instruction: the one just run loads SR, GBR, VBR, MACH,
    /// MACL or PR. (A delayed branch and its slot run as one step, so the gap the hardware leaves between them
    /// never shows; an interrupt right after the slot is taken, with the branch target as the PC it stacks.)
    pub irq_blocked: bool,
}

state!(Sh2 {
    r,
    pc,
    pr,
    sr,
    gbr,
    vbr,
    mach,
    macl,
    sleeping,
    irq_blocked
});

fn rd16(bus: &mut impl Bus, addr: u32) -> Result<u16, Fault> {
    if addr & 1 != 0 { Err(Fault) } else { Ok(bus.read16(addr)) }
}
fn rd32(bus: &mut impl Bus, addr: u32) -> Result<u32, Fault> {
    if addr & 3 != 0 { Err(Fault) } else { Ok(bus.read32(addr)) }
}
fn wr16(bus: &mut impl Bus, addr: u32, value: u16) -> Result<(), Fault> {
    if addr & 1 != 0 {
        Err(Fault)
    } else {
        bus.write16(addr, value);
        Ok(())
    }
}
fn wr32(bus: &mut impl Bus, addr: u32, value: u32) -> Result<(), Fault> {
    if addr & 3 != 0 {
        Err(Fault)
    } else {
        bus.write32(addr, value);
        Ok(())
    }
}

/// Instructions that may not sit in a delay slot: those that rewrite the PC, and the PC-relative ones.
fn illegal_in_slot(op: u16) -> bool {
    matches!(op >> 12, 0x9 | 0xa | 0xb | 0xd)
        || matches!(op & 0xf0ff, 0x0003 | 0x0023 | 0x402b | 0x400b)
        || matches!(op, 0x000b | 0x002b)
        || matches!(op & 0xff00, 0x8900 | 0x8b00 | 0x8d00 | 0x8f00 | 0xc300 | 0xc700)
}

impl Sh2 {
    pub fn new() -> Self {
        Self {
            r: [0; 16],
            pc: 0,
            pr: 0,
            sr: 0xf0,
            gbr: 0,
            vbr: 0,
            mach: 0,
            macl: 0,
            sleeping: false,
            irq_blocked: false,
        }
    }

    /// Power-on reset: PC and the stack pointer from the first two vectors, interrupts masked.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        *self = Self::new();
        self.pc = bus.read32(0);
        self.r[15] = bus.read32(4);
    }

    pub fn t(&self) -> bool {
        self.sr & SR_T != 0
    }

    fn set_t(&mut self, t: bool) {
        self.sr = (self.sr & !SR_T) | u32::from(t);
    }

    /// The interrupt mask, bits 7-4 of SR.
    pub fn mask(&self) -> u32 {
        (self.sr & SR_I) >> SR_I_SHIFT
    }

    /// An exception: SR and the PC to the stack, then the PC from the vector table.
    fn exception(&mut self, bus: &mut impl Bus, vector: u32, saved_pc: u32) {
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write32(self.r[15], self.sr);
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write32(self.r[15], saved_pc);
        self.pc = bus.read32(self.vbr.wrapping_add(vector * 4));
        self.sleeping = false;
    }

    /// An interrupt of this level (16 is the NMI) with its vector, taken unless it is masked or the last
    /// instruction blocked it. Returns the cycles it took.
    pub fn interrupt(&mut self, bus: &mut impl Bus, level: u32, vector: u32) -> Option<u32> {
        if self.irq_blocked || (level != 16 && level <= self.mask()) {
            return None;
        }
        let saved = self.pc;
        self.exception(bus, vector, saved);
        self.sr = (self.sr & !SR_I) | (level.min(15) << SR_I_SHIFT);
        Some(8)
    }

    /// Runs one instruction (and its delay slot) and returns its cycles.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        if self.sleeping {
            return 1;
        }
        self.irq_blocked = false;
        let at = self.pc;
        if at & 1 != 0 {
            self.exception(bus, VECTOR_CPU_ADDRESS_ERROR, at);
            return 8;
        }
        let op = bus.fetch16(at);
        self.pc = at.wrapping_add(2);
        match self.execute(bus, op, at) {
            Ok(cycles) => cycles,
            Err(Fault) => {
                self.exception(bus, VECTOR_CPU_ADDRESS_ERROR, at);
                8
            }
        }
    }

    /// A delayed branch: the instruction after it runs, then the PC takes the target.
    fn delayed(&mut self, bus: &mut impl Bus, at: u32, target: u32, cycles: u32) -> Result<u32, Fault> {
        let slot_at = at.wrapping_add(2);
        let slot = bus.fetch16(slot_at);
        if illegal_in_slot(slot) {
            self.exception(bus, VECTOR_SLOT_ILLEGAL, at);
            return Ok(8);
        }
        self.pc = slot_at.wrapping_add(2);
        let slot_cycles = self.execute(bus, slot, slot_at)?;
        self.pc = target;
        Ok(cycles + slot_cycles)
    }

    fn illegal(&mut self, bus: &mut impl Bus, at: u32) -> Result<u32, Fault> {
        self.exception(bus, VECTOR_ILLEGAL, at);
        Ok(8)
    }

    fn execute(&mut self, bus: &mut impl Bus, op: u16, at: u32) -> Result<u32, Fault> {
        let n = usize::from((op >> 8) & 15);
        let m = usize::from((op >> 4) & 15);
        let d4 = u32::from(op & 15);
        let simm = op as u8 as i8 as i32 as u32;
        let uimm = u32::from(op as u8);
        match op >> 12 {
            0x0 => match op & 15 {
                0x2 => {
                    let v = match m {
                        0 => self.sr,
                        1 => self.gbr,
                        2 => self.vbr,
                        _ => return self.illegal(bus, at),
                    };
                    self.r[n] = v;
                    Ok(1)
                }
                0x3 => match m {
                    0 | 2 => {
                        let base = at.wrapping_add(4).wrapping_add(self.r[n]);
                        if m == 0 {
                            self.pr = at.wrapping_add(4);
                        }
                        self.delayed(bus, at, base, 2)
                    }
                    _ => self.illegal(bus, at),
                },
                0x4 => {
                    bus.write8(self.r[0].wrapping_add(self.r[n]), self.r[m] as u8);
                    Ok(1)
                }
                0x5 => {
                    wr16(bus, self.r[0].wrapping_add(self.r[n]), self.r[m] as u16)?;
                    Ok(1)
                }
                0x6 => {
                    wr32(bus, self.r[0].wrapping_add(self.r[n]), self.r[m])?;
                    Ok(1)
                }
                0x7 => {
                    self.macl = self.r[n].wrapping_mul(self.r[m]);
                    Ok(2)
                }
                0x8 => match op {
                    0x0008 => {
                        self.sr &= !SR_T;
                        Ok(1)
                    }
                    0x0018 => {
                        self.sr |= SR_T;
                        Ok(1)
                    }
                    0x0028 => {
                        self.mach = 0;
                        self.macl = 0;
                        Ok(1)
                    }
                    _ => self.illegal(bus, at),
                },
                0x9 => match op & 0xf0ff {
                    0x0009 if op == 0x0009 => Ok(1),
                    0x0019 if op == 0x0019 => {
                        self.sr &= !(SR_M | SR_Q | SR_T);
                        Ok(1)
                    }
                    0x0029 => {
                        self.r[n] = self.sr & SR_T;
                        Ok(1)
                    }
                    _ => self.illegal(bus, at),
                },
                0xa => {
                    self.r[n] = match m {
                        0 => self.mach,
                        1 => self.macl,
                        2 => self.pr,
                        _ => return self.illegal(bus, at),
                    };
                    Ok(1)
                }
                0xb => match op {
                    0x000b => self.delayed(bus, at, self.pr, 2),
                    0x001b => {
                        self.sleeping = true;
                        Ok(3)
                    }
                    0x002b => {
                        let pc = rd32(bus, self.r[15])?;
                        let sr = rd32(bus, self.r[15].wrapping_add(4))?;
                        self.r[15] = self.r[15].wrapping_add(8);
                        self.sr = sr & SR_MASK;
                        self.delayed(bus, at, pc, 4)
                    }
                    _ => self.illegal(bus, at),
                },
                0xc => {
                    self.r[n] = i32::from(bus.read8(self.r[0].wrapping_add(self.r[m])) as i8) as u32;
                    Ok(1)
                }
                0xd => {
                    self.r[n] = i32::from(rd16(bus, self.r[0].wrapping_add(self.r[m]))? as i16) as u32;
                    Ok(1)
                }
                0xe => {
                    self.r[n] = rd32(bus, self.r[0].wrapping_add(self.r[m]))?;
                    Ok(1)
                }
                0xf => {
                    // MAC.L @Rm+,@Rn+
                    let a = rd32(bus, self.r[n])? as i32;
                    self.r[n] = self.r[n].wrapping_add(4);
                    let b = rd32(bus, self.r[m])? as i32;
                    self.r[m] = self.r[m].wrapping_add(4);
                    let mac = i128::from((u64::from(self.mach) << 32 | u64::from(self.macl)) as i64);
                    let mut result = mac + i128::from(a) * i128::from(b);
                    if self.sr & SR_S != 0 {
                        result = result.clamp(-(1 << 47), (1 << 47) - 1);
                    }
                    self.mach = (result >> 32) as u32;
                    self.macl = result as u32;
                    Ok(3)
                }
                _ => self.illegal(bus, at),
            },
            0x1 => {
                wr32(bus, self.r[n].wrapping_add(d4 * 4), self.r[m])?;
                Ok(1)
            }
            0x2 => match op & 15 {
                0x0 => {
                    bus.write8(self.r[n], self.r[m] as u8);
                    Ok(1)
                }
                0x1 => {
                    wr16(bus, self.r[n], self.r[m] as u16)?;
                    Ok(1)
                }
                0x2 => {
                    wr32(bus, self.r[n], self.r[m])?;
                    Ok(1)
                }
                0x4 => {
                    let a = self.r[n].wrapping_sub(1);
                    bus.write8(a, self.r[m] as u8);
                    self.r[n] = a;
                    Ok(1)
                }
                0x5 => {
                    let a = self.r[n].wrapping_sub(2);
                    wr16(bus, a, self.r[m] as u16)?;
                    self.r[n] = a;
                    Ok(1)
                }
                0x6 => {
                    let a = self.r[n].wrapping_sub(4);
                    wr32(bus, a, self.r[m])?;
                    self.r[n] = a;
                    Ok(1)
                }
                0x7 => {
                    // DIV0S
                    self.sr = (self.sr & !(SR_Q | SR_M | SR_T))
                        | if self.r[n] >> 31 != 0 { SR_Q } else { 0 }
                        | if self.r[m] >> 31 != 0 { SR_M } else { 0 }
                        | u32::from((self.r[n] ^ self.r[m]) >> 31 != 0);
                    Ok(1)
                }
                0x8 => {
                    self.set_t(self.r[n] & self.r[m] == 0);
                    Ok(1)
                }
                0x9 => {
                    self.r[n] &= self.r[m];
                    Ok(1)
                }
                0xa => {
                    self.r[n] ^= self.r[m];
                    Ok(1)
                }
                0xb => {
                    self.r[n] |= self.r[m];
                    Ok(1)
                }
                0xc => {
                    let x = self.r[n] ^ self.r[m];
                    self.set_t(x.to_le_bytes().contains(&0));
                    Ok(1)
                }
                0xd => {
                    self.r[n] = (self.r[m] << 16) | (self.r[n] >> 16);
                    Ok(1)
                }
                0xe => {
                    self.macl = (self.r[n] & 0xffff) * (self.r[m] & 0xffff);
                    Ok(1)
                }
                0xf => {
                    self.macl = (i32::from(self.r[n] as i16) * i32::from(self.r[m] as i16)) as u32;
                    Ok(1)
                }
                _ => self.illegal(bus, at),
            },
            0x3 => match op & 15 {
                0x0 => {
                    self.set_t(self.r[n] == self.r[m]);
                    Ok(1)
                }
                0x2 => {
                    self.set_t(self.r[n] >= self.r[m]);
                    Ok(1)
                }
                0x3 => {
                    self.set_t(self.r[n] as i32 >= self.r[m] as i32);
                    Ok(1)
                }
                0x4 => {
                    // DIV1
                    let old_q = self.sr & SR_Q != 0;
                    let mflag = self.sr & SR_M != 0;
                    let mut q = self.r[n] >> 31 != 0;
                    self.r[n] = (self.r[n] << 1) | (self.sr & SR_T);
                    let before = self.r[n];
                    let borrow = if old_q != mflag {
                        self.r[n] = before.wrapping_add(self.r[m]);
                        self.r[n] < before
                    } else {
                        self.r[n] = before.wrapping_sub(self.r[m]);
                        self.r[n] > before
                    };
                    // Whatever the old Q: M clear gives Q xor borrow, M set the opposite.
                    q = (q ^ borrow) ^ mflag;
                    self.sr = (self.sr & !(SR_Q | SR_T)) | if q { SR_Q } else { 0 } | u32::from(q == mflag);
                    Ok(1)
                }
                0x5 => {
                    let p = u64::from(self.r[n]) * u64::from(self.r[m]);
                    self.mach = (p >> 32) as u32;
                    self.macl = p as u32;
                    Ok(2)
                }
                0x6 => {
                    self.set_t(self.r[n] > self.r[m]);
                    Ok(1)
                }
                0x7 => {
                    self.set_t(self.r[n] as i32 > self.r[m] as i32);
                    Ok(1)
                }
                0x8 => {
                    self.r[n] = self.r[n].wrapping_sub(self.r[m]);
                    Ok(1)
                }
                0xa => {
                    let (a, b) = (self.r[n], self.r[m]);
                    let t = self.sr & SR_T;
                    let diff = a.wrapping_sub(b);
                    self.r[n] = diff.wrapping_sub(t);
                    self.set_t(a < diff || diff < self.r[n]);
                    Ok(1)
                }
                0xb => {
                    let (a, b) = (self.r[n], self.r[m]);
                    let diff = a.wrapping_sub(b);
                    self.r[n] = diff;
                    self.set_t((a ^ b) & (a ^ diff) & 0x8000_0000 != 0);
                    Ok(1)
                }
                0xc => {
                    self.r[n] = self.r[n].wrapping_add(self.r[m]);
                    Ok(1)
                }
                0xd => {
                    let p = i64::from(self.r[n] as i32) * i64::from(self.r[m] as i32);
                    self.mach = (p >> 32) as u32;
                    self.macl = p as u32;
                    Ok(2)
                }
                0xe => {
                    let (a, b) = (self.r[n], self.r[m]);
                    let t = self.sr & SR_T;
                    let sum = a.wrapping_add(b);
                    self.r[n] = sum.wrapping_add(t);
                    self.set_t(a > sum || sum > self.r[n]);
                    Ok(1)
                }
                0xf => {
                    let (a, b) = (self.r[n], self.r[m]);
                    let sum = a.wrapping_add(b);
                    self.r[n] = sum;
                    self.set_t(!(a ^ b) & (a ^ sum) & 0x8000_0000 != 0);
                    Ok(1)
                }
                _ => self.illegal(bus, at),
            },
            0x4 => self.group4(bus, op, at),
            0x5 => {
                self.r[n] = rd32(bus, self.r[m].wrapping_add(d4 * 4))?;
                Ok(1)
            }
            0x6 => match op & 15 {
                0x0 => {
                    self.r[n] = i32::from(bus.read8(self.r[m]) as i8) as u32;
                    Ok(1)
                }
                0x1 => {
                    self.r[n] = i32::from(rd16(bus, self.r[m])? as i16) as u32;
                    Ok(1)
                }
                0x2 => {
                    self.r[n] = rd32(bus, self.r[m])?;
                    Ok(1)
                }
                0x3 => {
                    self.r[n] = self.r[m];
                    Ok(1)
                }
                0x4 => {
                    let v = i32::from(bus.read8(self.r[m]) as i8) as u32;
                    if m != n {
                        self.r[m] = self.r[m].wrapping_add(1);
                    }
                    self.r[n] = v;
                    Ok(1)
                }
                0x5 => {
                    let v = i32::from(rd16(bus, self.r[m])? as i16) as u32;
                    if m != n {
                        self.r[m] = self.r[m].wrapping_add(2);
                    }
                    self.r[n] = v;
                    Ok(1)
                }
                0x6 => {
                    let v = rd32(bus, self.r[m])?;
                    if m != n {
                        self.r[m] = self.r[m].wrapping_add(4);
                    }
                    self.r[n] = v;
                    Ok(1)
                }
                0x7 => {
                    self.r[n] = !self.r[m];
                    Ok(1)
                }
                0x8 => {
                    let v = self.r[m];
                    self.r[n] = (v & 0xffff_0000) | ((v & 0xff) << 8) | ((v >> 8) & 0xff);
                    Ok(1)
                }
                0x9 => {
                    self.r[n] = self.r[m].rotate_left(16);
                    Ok(1)
                }
                0xa => {
                    let t = self.sr & SR_T;
                    let v = self.r[m];
                    let diff = 0u32.wrapping_sub(v);
                    self.r[n] = diff.wrapping_sub(t);
                    self.set_t(diff != 0 || diff < self.r[n]);
                    Ok(1)
                }
                0xb => {
                    self.r[n] = 0u32.wrapping_sub(self.r[m]);
                    Ok(1)
                }
                0xc => {
                    self.r[n] = self.r[m] & 0xff;
                    Ok(1)
                }
                0xd => {
                    self.r[n] = self.r[m] & 0xffff;
                    Ok(1)
                }
                0xe => {
                    self.r[n] = self.r[m] as i8 as i32 as u32;
                    Ok(1)
                }
                _ => {
                    self.r[n] = self.r[m] as i16 as i32 as u32;
                    Ok(1)
                }
            },
            0x7 => {
                self.r[n] = self.r[n].wrapping_add(simm);
                Ok(1)
            }
            0x8 => match (op >> 8) & 15 {
                0x0 => {
                    bus.write8(self.r[m].wrapping_add(d4), self.r[0] as u8);
                    Ok(1)
                }
                0x1 => {
                    wr16(bus, self.r[m].wrapping_add(d4 * 2), self.r[0] as u16)?;
                    Ok(1)
                }
                0x4 => {
                    self.r[0] = i32::from(bus.read8(self.r[m].wrapping_add(d4)) as i8) as u32;
                    Ok(1)
                }
                0x5 => {
                    self.r[0] = i32::from(rd16(bus, self.r[m].wrapping_add(d4 * 2))? as i16) as u32;
                    Ok(1)
                }
                0x8 => {
                    self.set_t(self.r[0] == simm);
                    Ok(1)
                }
                0x9 | 0xb => {
                    let want = (op >> 8) & 2 == 0;
                    if self.t() == want {
                        self.pc = at.wrapping_add(4).wrapping_add(simm << 1);
                        Ok(3)
                    } else {
                        Ok(1)
                    }
                }
                0xd | 0xf => {
                    let want = (op >> 8) & 2 == 0;
                    if self.t() == want {
                        let target = at.wrapping_add(4).wrapping_add(simm << 1);
                        self.delayed(bus, at, target, 2)
                    } else {
                        Ok(1)
                    }
                }
                _ => self.illegal(bus, at),
            },
            0x9 => {
                let a = at.wrapping_add(4).wrapping_add(uimm * 2);
                self.r[n] = i32::from(rd16(bus, a)? as i16) as u32;
                Ok(1)
            }
            0xa | 0xb => {
                let disp = ((i32::from(op & 0xfff) << 20) >> 20) as u32;
                let target = at.wrapping_add(4).wrapping_add(disp << 1);
                if op >> 12 == 0xb {
                    self.pr = at.wrapping_add(4);
                }
                self.delayed(bus, at, target, 2)
            }
            0xc => self.groupc(bus, op, at),
            0xd => {
                let a = (at.wrapping_add(4) & !3).wrapping_add(uimm * 4);
                self.r[n] = rd32(bus, a)?;
                Ok(1)
            }
            0xe => {
                self.r[n] = simm;
                Ok(1)
            }
            _ => self.illegal(bus, at),
        }
    }

    fn group4(&mut self, bus: &mut impl Bus, op: u16, at: u32) -> Result<u32, Fault> {
        let n = usize::from((op >> 8) & 15);
        if op & 15 == 0xf {
            // MAC.W @Rm+,@Rn+
            let a = i64::from(rd16(bus, self.r[n])? as i16);
            self.r[n] = self.r[n].wrapping_add(2);
            let m = usize::from((op >> 4) & 15);
            let b = i64::from(rd16(bus, self.r[m])? as i16);
            self.r[m] = self.r[m].wrapping_add(2);
            let product = a * b;
            if self.sr & SR_S == 0 {
                let mac = (u64::from(self.mach) << 32 | u64::from(self.macl)) as i64;
                let sum = mac.wrapping_add(product) as u64;
                self.mach = (sum >> 32) as u32;
                self.macl = sum as u32;
            } else {
                let sum = i64::from(self.macl as i32) + product;
                if sum > i64::from(i32::MAX) {
                    self.macl = 0x7fff_ffff;
                    self.mach |= 1;
                } else if sum < i64::from(i32::MIN) {
                    self.macl = 0x8000_0000;
                    self.mach |= 1;
                } else {
                    self.macl = sum as u32;
                }
            }
            return Ok(3);
        }
        let v = self.r[n];
        match op & 0xff {
            0x00 => {
                self.set_t(v >> 31 != 0);
                self.r[n] = v << 1;
            }
            0x01 => {
                self.set_t(v & 1 != 0);
                self.r[n] = v >> 1;
            }
            0x04 => {
                self.set_t(v >> 31 != 0);
                self.r[n] = v.rotate_left(1);
            }
            0x05 => {
                self.set_t(v & 1 != 0);
                self.r[n] = v.rotate_right(1);
            }
            0x08 => self.r[n] = v << 2,
            0x09 => self.r[n] = v >> 2,
            0x10 => {
                self.r[n] = v.wrapping_sub(1);
                self.set_t(self.r[n] == 0);
            }
            0x11 => self.set_t(v as i32 >= 0),
            0x15 => self.set_t(v as i32 > 0),
            0x18 => self.r[n] = v << 8,
            0x19 => self.r[n] = v >> 8,
            0x20 => {
                self.set_t(v >> 31 != 0);
                self.r[n] = v << 1;
            }
            0x21 => {
                self.set_t(v & 1 != 0);
                self.r[n] = ((v as i32) >> 1) as u32;
            }
            0x24 => {
                let t = self.sr & SR_T;
                self.set_t(v >> 31 != 0);
                self.r[n] = (v << 1) | t;
            }
            0x25 => {
                let t = self.sr & SR_T;
                self.set_t(v & 1 != 0);
                self.r[n] = (v >> 1) | (t << 31);
            }
            0x28 => self.r[n] = v << 16,
            0x29 => self.r[n] = v >> 16,
            // STS.L and STC.L: to @-Rn
            0x02 | 0x12 | 0x22 | 0x03 | 0x13 | 0x23 => {
                let value = match op & 0xff {
                    0x02 => self.mach,
                    0x12 => self.macl,
                    0x22 => self.pr,
                    0x03 => self.sr,
                    0x13 => self.gbr,
                    _ => self.vbr,
                };
                let a = v.wrapping_sub(4);
                wr32(bus, a, value)?;
                self.r[n] = a;
                return Ok(if op & 1 != 0 { 2 } else { 1 });
            }
            // LDS.L and LDC.L: from @Rm+ (the register is Rn in the encoding)
            0x06 | 0x16 | 0x26 | 0x07 | 0x17 | 0x27 => {
                let value = rd32(bus, v)?;
                self.r[n] = v.wrapping_add(4);
                match op & 0xff {
                    0x06 => self.mach = value,
                    0x16 => self.macl = value,
                    0x26 => self.pr = value,
                    0x07 => self.sr = value & SR_MASK,
                    0x17 => self.gbr = value,
                    _ => self.vbr = value,
                }
                self.irq_blocked = true;
                return Ok(if op & 1 != 0 { 3 } else { 1 });
            }
            0x0a | 0x1a | 0x2a | 0x0e | 0x1e | 0x2e => {
                match op & 0xff {
                    0x0a => self.mach = v,
                    0x1a => self.macl = v,
                    0x2a => self.pr = v,
                    0x0e => self.sr = v & SR_MASK,
                    0x1e => self.gbr = v,
                    _ => self.vbr = v,
                }
                self.irq_blocked = true;
                return Ok(1);
            }
            0x0b => {
                self.pr = at.wrapping_add(4);
                return self.delayed(bus, at, v, 2);
            }
            0x2b => return self.delayed(bus, at, v, 2),
            0x1b => {
                // TAS.B @Rn
                let byte = bus.read8(v);
                self.set_t(byte == 0);
                bus.write8(v, byte | 0x80);
                return Ok(4);
            }
            _ => return self.illegal(bus, at),
        }
        Ok(1)
    }

    fn groupc(&mut self, bus: &mut impl Bus, op: u16, at: u32) -> Result<u32, Fault> {
        let imm = u32::from(op as u8);
        let gbr_disp = |scale: u32| self.gbr.wrapping_add(imm * scale);
        let r0_gbr = self.gbr.wrapping_add(self.r[0]);
        match (op >> 8) & 15 {
            0x0 => bus.write8(gbr_disp(1), self.r[0] as u8),
            0x1 => wr16(bus, gbr_disp(2), self.r[0] as u16)?,
            0x2 => wr32(bus, gbr_disp(4), self.r[0])?,
            0x3 => {
                // TRAPA #imm: the vector is the immediate; the PC stacked is the next instruction's.
                let saved = self.pc;
                self.exception(bus, imm, saved);
                return Ok(8);
            }
            0x4 => self.r[0] = i32::from(bus.read8(gbr_disp(1)) as i8) as u32,
            0x5 => self.r[0] = i32::from(rd16(bus, gbr_disp(2))? as i16) as u32,
            0x6 => self.r[0] = rd32(bus, gbr_disp(4))?,
            0x7 => self.r[0] = (at.wrapping_add(4) & !3).wrapping_add(imm * 4),
            0x8 => {
                let t = self.r[0] & imm == 0;
                self.set_t(t);
            }
            0x9 => self.r[0] &= imm,
            0xa => self.r[0] ^= imm,
            0xb => self.r[0] |= imm,
            0xc => {
                let t = u32::from(bus.read8(r0_gbr)) & imm == 0;
                self.set_t(t);
                return Ok(3);
            }
            0xd..=0xf => {
                let byte = u32::from(bus.read8(r0_gbr));
                let new = match (op >> 8) & 15 {
                    0xd => byte & imm,
                    0xe => byte ^ imm,
                    _ => byte | imm,
                };
                bus.write8(r0_gbr, new as u8);
                return Ok(3);
            }
            _ => unreachable!(),
        }
        Ok(1)
    }
}

impl Default for Sh2 {
    fn default() -> Self {
        Self::new()
    }
}
