//! Hitachi SH-4 (SH7750) CPU: the integer and system instructions, exceptions and delay slots.
//!
//! The core owns the registers only. Memory, the address map (P0-P4), the MMU, the caches and the on-chip
//! peripherals belong to whatever implements [`Bus`]: the CPU hands it the virtual address as it computed it.
//! A bus that wants the hardware's alignment rules returns an address error from a misaligned access.
//! The floating-point instructions are in `fpu.rs`.

/// SR bits.
pub const SR_T: u32 = 1;
pub const SR_S: u32 = 1 << 1;
pub const SR_IMASK: u32 = 0xF << 4;
pub const SR_Q: u32 = 1 << 8;
pub const SR_M: u32 = 1 << 9;
pub const SR_FD: u32 = 1 << 15;
pub const SR_BL: u32 = 1 << 28;
pub const SR_RB: u32 = 1 << 29;
pub const SR_MD: u32 = 1 << 30;
const SR_MASK: u32 = 0x700083F3;

/// FPSCR bits.
pub const FPSCR_DN: u32 = 1 << 18;
pub const FPSCR_PR: u32 = 1 << 19;
pub const FPSCR_SZ: u32 = 1 << 20;
pub const FPSCR_FR: u32 = 1 << 21;
pub const FPSCR_MASK: u32 = 0x003F_FFFF;

/// An exception the CPU takes: EXPEVT code, offset from VBR of its handler and, for address and TLB
/// exceptions, the address that caused it (TEA).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub code: u32,
    pub offset: u32,
    pub tea: Option<u32>,
    /// The exception comes after its instruction (TRAPA): SPC is the next instruction, not this one.
    pub resume: bool,
}

impl Fault {
    pub const fn new(code: u32, offset: u32) -> Fault {
        Fault { code, offset, tea: None, resume: false }
    }
    pub const fn address_error_read(addr: u32) -> Fault {
        Fault { code: 0x0E0, offset: 0x100, tea: Some(addr), resume: false }
    }
    pub const fn address_error_write(addr: u32) -> Fault {
        Fault { code: 0x100, offset: 0x100, tea: Some(addr), resume: false }
    }
}

/// Memory as the CPU sees it. Addresses are the virtual ones the program computed; `fetch` is an instruction
/// fetch (the instruction cache and the instruction TLB), the rest are operand accesses.
pub trait Bus {
    fn fetch(&mut self, addr: u32) -> Result<u16, Fault>;
    fn read8(&mut self, addr: u32) -> Result<u8, Fault>;
    fn read16(&mut self, addr: u32) -> Result<u16, Fault>;
    fn read32(&mut self, addr: u32) -> Result<u32, Fault>;
    fn read64(&mut self, addr: u32) -> Result<u64, Fault>;
    fn write8(&mut self, addr: u32, value: u8) -> Result<(), Fault>;
    fn write16(&mut self, addr: u32, value: u16) -> Result<(), Fault>;
    fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault>;
    fn write64(&mut self, addr: u32, value: u64) -> Result<(), Fault>;
    /// PREF @Rn: a store-queue flush when the address is in the store-queue area, otherwise a cache prefetch.
    fn pref(&mut self, _addr: u32) {}
    /// LDTLB: loads the UTLB entry that PTEH, PTEL and PTEA describe.
    fn ldtlb(&mut self) {}
    /// An exception or interrupt was taken: the values of TRA, EXPEVT, INTEVT and TEA, which programs read at
    /// 0xFF000020-0xFF00000C to find out what happened.
    fn events(&mut self, _tra: u32, _expevt: u32, _intevt: u32, _tea: u32) {}
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sh4 {
    /// R0-R15 as the program sees them now; R0-R7 are the bank SR selects.
    pub r: [u32; 16],
    /// R0-R7 of the other bank (what LDC/STC Rm_BANK reaches).
    pub r_bank: [u32; 8],
    pub pc: u32,
    pub pr: u32,
    pub gbr: u32,
    pub vbr: u32,
    pub ssr: u32,
    pub spc: u32,
    pub sgr: u32,
    pub dbr: u32,
    pub mach: u32,
    pub macl: u32,
    pub sr: u32,
    pub fpscr: u32,
    pub fpul: u32,
    /// The two banks of floating-point registers; FPSCR.FR says which is FR and which is XF.
    pub fp: [[u32; 16]; 2],
    pub tra: u32,
    pub expevt: u32,
    pub intevt: u32,
    pub tea: u32,
    /// The target of a delayed branch whose slot has not run yet.
    pub(crate) delay: Option<u32>,
    /// The instruction being executed is a delay slot.
    pub(crate) in_slot: bool,
    next_pc: u32,
    /// RTE's SSR, to become SR when its delay slot has run.
    restore_sr: Option<u32>,
    pub sleeping: bool,
    /// Run privileged and floating-point instructions whatever SR.MD and SR.FD say. The console never does;
    /// the reference interpreter of SingleStepTests/sh4 does not check them, and the tests need this.
    pub relaxed: bool,
}

impl Default for Sh4 {
    fn default() -> Self {
        let mut cpu = Sh4 {
            r: [0; 16],
            r_bank: [0; 8],
            pc: 0,
            pr: 0,
            gbr: 0,
            vbr: 0,
            ssr: 0,
            spc: 0,
            sgr: 0,
            dbr: 0,
            mach: 0,
            macl: 0,
            sr: 0,
            fpscr: 0,
            fpul: 0,
            fp: [[0; 16]; 2],
            tra: 0,
            expevt: 0,
            intevt: 0,
            tea: 0,
            delay: None,
            in_slot: false,
            next_pc: 0,
            restore_sr: None,
            sleeping: false,
            relaxed: false,
        };
        cpu.reset();
        cpu
    }
}

impl Sh4 {
    pub fn new() -> Sh4 {
        Sh4::default()
    }

    /// A power-on reset: privileged, register bank 1, interrupts blocked, running from P2 at 0xA0000000.
    pub fn reset(&mut self) {
        self.r = [0; 16];
        self.r_bank = [0; 8];
        self.sr = SR_MD | SR_RB | SR_BL | SR_IMASK;
        self.swap_banks();
        self.pc = 0xA000_0000;
        self.vbr = 0;
        self.fpscr = 0x0004_0001;
        self.expevt = 0;
        self.delay = None;
        self.in_slot = false;
        self.sleeping = false;
    }

    /// Whether the delayed-branch slot is pending: no interrupt can be taken between a branch and its slot.
    pub fn in_delay_slot(&self) -> bool {
        self.delay.is_some()
    }

    /// Replaces the state of the delayed branch (used to load tests and save states).
    pub fn set_delay(&mut self, target: Option<u32>) {
        self.delay = target;
    }

    pub fn delay(&self) -> Option<u32> {
        self.delay
    }

    /// The register bank R0-R7 reaches: bank 1 only in privileged mode with SR.RB set.
    fn bank(sr: u32) -> bool {
        sr & (SR_MD | SR_RB) == (SR_MD | SR_RB)
    }

    fn swap_banks(&mut self) {
        for i in 0..8 {
            std::mem::swap(&mut self.r[i], &mut self.r_bank[i]);
        }
    }

    /// Writes SR, switching the register bank when the one in use changes.
    pub fn set_sr(&mut self, value: u32) {
        let old = self.sr;
        self.sr = value & SR_MASK;
        if self.sr & SR_MD == 0 {
            self.sr &= !SR_RB;
        }
        if Self::bank(old) != Self::bank(self.sr) {
            self.swap_banks();
        }
    }

    pub fn set_fpscr(&mut self, value: u32) {
        self.fpscr = value & FPSCR_MASK;
    }

    #[inline]
    fn t(&self) -> u32 {
        self.sr & SR_T
    }

    #[inline]
    fn set_t(&mut self, value: bool) {
        self.sr = (self.sr & !SR_T) | value as u32;
    }

    /// Takes an exception. `pc` is the instruction that raised it.
    fn enter<B: Bus>(&mut self, bus: &mut B, fault: Fault) {
        self.spc = if fault.resume {
            self.pc.wrapping_add(2)
        } else if self.in_slot {
            self.pc.wrapping_sub(2)
        } else {
            self.pc
        };
        self.ssr = self.sr;
        self.sgr = self.r[15];
        self.set_sr(self.sr | SR_MD | SR_RB | SR_BL);
        self.expevt = fault.code;
        if let Some(addr) = fault.tea {
            self.tea = addr;
        }
        self.pc = self.vbr.wrapping_add(fault.offset);
        self.delay = None;
        self.sleeping = false;
        bus.events(self.tra, self.expevt, self.intevt, self.tea);
    }

    /// Returns from an exception as RTE does without a delay slot: the PC and SR come back from SPC and SSR.
    pub fn return_from_exception(&mut self) {
        self.pc = self.spc;
        let ssr = self.ssr;
        self.set_sr(ssr);
        self.delay = None;
    }

    /// Whether an interrupt of this level would be taken now.
    pub fn accepts_interrupt(&self, level: u32) -> bool {
        self.sr & SR_BL == 0 && level > (self.sr & SR_IMASK) >> 4 && self.delay.is_none()
    }

    /// Takes an interrupt: SPC is the instruction that would have run next, the handler is at VBR + 0x600.
    pub fn raise_interrupt<B: Bus>(&mut self, bus: &mut B, intevt: u32) {
        self.in_slot = false;
        if self.sleeping {
            // SLEEP waits with the PC on itself; the interrupt returns to the instruction after it.
            self.pc = self.pc.wrapping_add(2);
        }
        self.spc = self.pc;
        self.ssr = self.sr;
        self.sgr = self.r[15];
        self.set_sr(self.sr | SR_MD | SR_RB | SR_BL);
        self.intevt = intevt;
        self.pc = self.vbr.wrapping_add(0x600);
        self.delay = None;
        self.sleeping = false;
        bus.events(self.tra, self.expevt, self.intevt, self.tea);
    }

    fn illegal(&self) -> Fault {
        Fault::new(if self.in_slot { 0x1A0 } else { 0x180 }, 0x100)
    }

    fn privileged(&self) -> Result<(), Fault> {
        if self.sr & SR_MD == 0 && !self.relaxed { Err(self.illegal()) } else { Ok(()) }
    }

    /// A branch or a PC-relative load is no instruction for a delay slot.
    fn not_in_slot(&self) -> Result<(), Fault> {
        if self.in_slot { Err(Fault::new(0x1A0, 0x100)) } else { Ok(()) }
    }

    pub(crate) fn fpu_enabled(&self) -> Result<(), Fault> {
        if self.sr & SR_FD != 0 && !self.relaxed {
            Err(Fault::new(if self.in_slot { 0x820 } else { 0x800 }, 0x100))
        } else {
            Ok(())
        }
    }

    /// Runs one instruction (a delay slot is an instruction of its own) and returns the clocks it took.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        if self.sleeping {
            return 1;
        }
        let pc = self.pc;
        self.in_slot = self.delay.is_some();
        let result = match bus.fetch(pc) {
            Ok(op) => self.run_op(bus, op as u32),
            Err(fault) => Err(fault),
        };
        let _ = self.finish_step(bus, result);
        1
    }

    /// What `step` does for an instruction that is already fetched (the recompiler has it): the same in every way
    /// but the fetch.
    pub(crate) fn step_op<B: Bus>(&mut self, bus: &mut B, op: u32) -> bool {
        self.in_slot = self.delay.is_some();
        let result = self.run_op(bus, op);
        self.finish_step(bus, result)
    }

    fn run_op<B: Bus>(&mut self, bus: &mut B, op: u32) -> Result<Option<u32>, Fault> {
        let slot = self.delay.take();
        self.next_pc = self.pc.wrapping_add(2);
        self.exec(bus, op).map(|()| slot)
    }

    /// Whether the instruction went through (false: an exception was taken).
    fn finish_step<B: Bus>(&mut self, bus: &mut B, result: Result<Option<u32>, Fault>) -> bool {
        match result {
            Ok(slot) => {
                self.pc = slot.unwrap_or(self.next_pc);
                if slot.is_some()
                    && let Some(sr) = self.restore_sr.take()
                {
                    self.set_sr(sr);
                }
                true
            }
            Err(fault) => {
                self.restore_sr = None;
                self.enter(bus, fault);
                false
            }
        }
    }

    /// One floating-point instruction for the recompiler, which has it at `pc` outside a delay slot: what `step`
    /// does for it without the fetch and the rest. False when it raised an exception (the CPU is at its handler).
    pub(crate) fn jit_fpu<B: Bus>(&mut self, bus: &mut B, op: u32, pc: u32) -> bool {
        self.pc = pc;
        self.in_slot = false;
        self.next_pc = pc.wrapping_add(2);
        match self.exec_fpu(bus, op) {
            Ok(()) => true,
            Err(fault) => {
                self.restore_sr = None;
                self.enter(bus, fault);
                false
            }
        }
    }

    fn push<B: Bus>(&mut self, bus: &mut B, n: usize, value: u32) -> Result<(), Fault> {
        let addr = self.r[n].wrapping_sub(4);
        bus.write32(addr, value)?;
        self.r[n] = addr;
        Ok(())
    }

    fn pop<B: Bus>(&mut self, bus: &mut B, m: usize) -> Result<u32, Fault> {
        let value = bus.read32(self.r[m])?;
        self.r[m] = self.r[m].wrapping_add(4);
        Ok(value)
    }

    fn delayed_branch(&mut self, target: u32) {
        self.delay = Some(target);
    }

    fn exec<B: Bus>(&mut self, bus: &mut B, op: u32) -> Result<(), Fault> {
        let n = ((op >> 8) & 15) as usize;
        let m = ((op >> 4) & 15) as usize;
        let pc = self.pc;
        let rn = self.r[n];
        let rm = self.r[m];
        match op >> 12 {
            0x0 => match op & 15 {
                0x2 => {
                    let v = match m {
                        0x0 => self.privileged().map(|()| self.sr)?,
                        0x1 => self.gbr,
                        0x2 => self.privileged().map(|()| self.vbr)?,
                        0x3 => self.privileged().map(|()| self.ssr)?,
                        0x4 => self.privileged().map(|()| self.spc)?,
                        8..=15 => self.privileged().map(|()| self.r_bank[m & 7])?,
                        _ => return Err(self.illegal()),
                    };
                    self.r[n] = v;
                }
                0x3 => match m {
                    0x0 => {
                        self.not_in_slot()?;
                        self.pr = pc.wrapping_add(4);
                        self.delayed_branch(pc.wrapping_add(4).wrapping_add(rn));
                    }
                    0x2 => {
                        self.not_in_slot()?;
                        self.delayed_branch(pc.wrapping_add(4).wrapping_add(rn));
                    }
                    0x8 => bus.pref(rn),
                    0x9..=0xB => {} // OCBI, OCBP, OCBWB: there is no cache to act on
                    0xC => bus.write32(rn, self.r[0])?, // MOVCA.L
                    _ => return Err(self.illegal()),
                },
                0x4 => bus.write8(rn.wrapping_add(self.r[0]), rm as u8)?,
                0x5 => bus.write16(rn.wrapping_add(self.r[0]), rm as u16)?,
                0x6 => bus.write32(rn.wrapping_add(self.r[0]), rm)?,
                0x7 => self.macl = rn.wrapping_mul(rm),
                0x8 => match m {
                    0x0 => self.set_t(false),
                    0x1 => self.set_t(true),
                    0x2 => {
                        self.mach = 0;
                        self.macl = 0;
                    }
                    0x3 => {
                        self.privileged()?;
                        bus.ldtlb();
                    }
                    0x4 => self.sr &= !SR_S,
                    0x5 => self.sr |= SR_S,
                    _ => return Err(self.illegal()),
                },
                0x9 => match m {
                    0x0 => {}
                    0x1 => self.sr &= !(SR_M | SR_Q | SR_T),
                    0x2 => self.r[n] = self.t(),
                    _ => return Err(self.illegal()),
                },
                0xA => {
                    let v = match m {
                        0x0 => self.mach,
                        0x1 => self.macl,
                        0x2 => self.pr,
                        0x3 => self.privileged().map(|()| self.sgr)?,
                        0x5 => self.fpu_enabled().map(|()| self.fpul)?,
                        0x6 => self.fpu_enabled().map(|()| self.fpscr)?,
                        0xF => self.privileged().map(|()| self.dbr)?,
                        _ => return Err(self.illegal()),
                    };
                    self.r[n] = v;
                }
                0xB => match m {
                    0x0 => {
                        self.not_in_slot()?;
                        self.delayed_branch(self.pr);
                    }
                    0x1 => {
                        self.privileged()?;
                        self.sleeping = true;
                        self.next_pc = pc;
                    }
                    0x2 => {
                        self.privileged()?;
                        self.not_in_slot()?;
                        // The slot still runs with the old SR and register bank.
                        self.delayed_branch(self.spc);
                        self.restore_sr = Some(self.ssr);
                    }
                    0x3 => return Err(Fault::new(0x1E0, 0x100)),
                    _ => return Err(self.illegal()),
                },
                0xC => self.r[n] = bus.read8(rm.wrapping_add(self.r[0]))? as i8 as u32,
                0xD => self.r[n] = bus.read16(rm.wrapping_add(self.r[0]))? as i16 as u32,
                0xE => self.r[n] = bus.read32(rm.wrapping_add(self.r[0]))?,
                0xF => self.mac_l(bus, n, m)?,
                _ => return Err(self.illegal()),
            },
            0x1 => bus.write32(rn.wrapping_add((op & 15) << 2), rm)?,
            0x2 => match op & 15 {
                0x0 => bus.write8(rn, rm as u8)?,
                0x1 => bus.write16(rn, rm as u16)?,
                0x2 => bus.write32(rn, rm)?,
                0x4 => {
                    let addr = rn.wrapping_sub(1);
                    bus.write8(addr, rm as u8)?;
                    self.r[n] = addr;
                }
                0x5 => {
                    let addr = rn.wrapping_sub(2);
                    bus.write16(addr, rm as u16)?;
                    self.r[n] = addr;
                }
                0x6 => {
                    let addr = rn.wrapping_sub(4);
                    bus.write32(addr, rm)?;
                    self.r[n] = addr;
                }
                0x7 => {
                    self.sr = (self.sr & !(SR_Q | SR_M | SR_T))
                        | ((rn >> 31) << 8)
                        | ((rm >> 31) << 9)
                        | (((rn ^ rm) >> 31) & 1);
                }
                0x8 => self.set_t(rn & rm == 0),
                0x9 => self.r[n] = rn & rm,
                0xA => self.r[n] = rn ^ rm,
                0xB => self.r[n] = rn | rm,
                0xC => {
                    let x = rn ^ rm;
                    self.set_t(x & 0xFF == 0 || x & 0xFF00 == 0 || x & 0xFF_0000 == 0 || x & 0xFF00_0000 == 0);
                }
                0xD => self.r[n] = (rm << 16) | (rn >> 16),
                0xE => self.macl = (rn & 0xFFFF) * (rm & 0xFFFF),
                0xF => self.macl = (rn as i16 as i32 * rm as i16 as i32) as u32,
                _ => return Err(self.illegal()),
            },
            0x3 => match op & 15 {
                0x0 => self.set_t(rn == rm),
                0x2 => self.set_t(rn >= rm),
                0x3 => self.set_t(rn as i32 >= rm as i32),
                0x4 => self.div1(n, m),
                0x5 => {
                    let p = rn as u64 * rm as u64;
                    self.mach = (p >> 32) as u32;
                    self.macl = p as u32;
                }
                0x6 => self.set_t(rn > rm),
                0x7 => self.set_t(rn as i32 > rm as i32),
                0x8 => self.r[n] = rn.wrapping_sub(rm),
                0xA => {
                    let (a, b1) = rn.overflowing_sub(rm);
                    let (b, b2) = a.overflowing_sub(self.t());
                    self.r[n] = b;
                    self.set_t(b1 | b2);
                }
                0xB => {
                    let (v, overflow) = (rn as i32).overflowing_sub(rm as i32);
                    self.r[n] = v as u32;
                    self.set_t(overflow);
                }
                0xC => self.r[n] = rn.wrapping_add(rm),
                0xD => {
                    let p = rn as i32 as i64 * rm as i32 as i64;
                    self.mach = (p >> 32) as u32;
                    self.macl = p as u32;
                }
                0xE => {
                    let (a, c1) = rn.overflowing_add(rm);
                    let (b, c2) = a.overflowing_add(self.t());
                    self.r[n] = b;
                    self.set_t(c1 | c2);
                }
                0xF => {
                    let (v, overflow) = (rn as i32).overflowing_add(rm as i32);
                    self.r[n] = v as u32;
                    self.set_t(overflow);
                }
                _ => return Err(self.illegal()),
            },
            0x4 => self.exec4(bus, op, n, m)?,
            0x5 => self.r[n] = bus.read32(rm.wrapping_add((op & 15) << 2))?,
            0x6 => match op & 15 {
                0x0 => self.r[n] = bus.read8(rm)? as i8 as u32,
                0x1 => self.r[n] = bus.read16(rm)? as i16 as u32,
                0x2 => self.r[n] = bus.read32(rm)?,
                0x3 => self.r[n] = rm,
                0x4 => {
                    let v = bus.read8(rm)? as i8 as u32;
                    if n != m {
                        self.r[m] = rm.wrapping_add(1);
                    }
                    self.r[n] = v;
                }
                0x5 => {
                    let v = bus.read16(rm)? as i16 as u32;
                    if n != m {
                        self.r[m] = rm.wrapping_add(2);
                    }
                    self.r[n] = v;
                }
                0x6 => {
                    let v = bus.read32(rm)?;
                    if n != m {
                        self.r[m] = rm.wrapping_add(4);
                    }
                    self.r[n] = v;
                }
                0x7 => self.r[n] = !rm,
                0x8 => self.r[n] = (rm & 0xFFFF_0000) | ((rm & 0xFF) << 8) | ((rm >> 8) & 0xFF),
                0x9 => self.r[n] = rm.rotate_left(16),
                0xA => {
                    let (a, b1) = 0u32.overflowing_sub(rm);
                    let (b, b2) = a.overflowing_sub(self.t());
                    self.r[n] = b;
                    self.set_t(b1 | b2);
                }
                0xB => self.r[n] = 0u32.wrapping_sub(rm),
                0xC => self.r[n] = rm & 0xFF,
                0xD => self.r[n] = rm & 0xFFFF,
                0xE => self.r[n] = rm as i8 as u32,
                0xF => self.r[n] = rm as i16 as u32,
                _ => unreachable!(),
            },
            0x7 => self.r[n] = rn.wrapping_add(op as i8 as u32),
            0x8 => {
                let disp = op & 15;
                match n {
                    0x0 => bus.write8(rm.wrapping_add(disp), self.r[0] as u8)?,
                    0x1 => bus.write16(rm.wrapping_add(disp << 1), self.r[0] as u16)?,
                    0x4 => self.r[0] = bus.read8(rm.wrapping_add(disp))? as i8 as u32,
                    0x5 => self.r[0] = bus.read16(rm.wrapping_add(disp << 1))? as i16 as u32,
                    0x8 => self.set_t(self.r[0] == op as i8 as u32),
                    0x9 | 0xB | 0xD | 0xF => {
                        self.not_in_slot()?;
                        let target = pc.wrapping_add(4).wrapping_add(((op as i8 as i32) << 1) as u32);
                        let taken = (self.t() != 0) == (n & 2 == 0);
                        if n < 0xD {
                            if taken {
                                self.next_pc = target;
                            }
                        } else {
                            self.delayed_branch(if taken { target } else { pc.wrapping_add(4) });
                        }
                    }
                    _ => return Err(self.illegal()),
                }
            }
            0x9 => {
                self.not_in_slot()?;
                let addr = pc.wrapping_add(4).wrapping_add((op & 0xFF) << 1);
                self.r[n] = bus.read16(addr)? as i16 as u32;
            }
            0xA | 0xB => {
                self.not_in_slot()?;
                let disp = (((op << 20) as i32) >> 19) as u32;
                if op >> 12 == 0xB {
                    self.pr = pc.wrapping_add(4);
                }
                self.delayed_branch(pc.wrapping_add(4).wrapping_add(disp));
            }
            0xC => self.exec_c(bus, op)?,
            0xD => {
                self.not_in_slot()?;
                let addr = (pc & !3).wrapping_add(4).wrapping_add((op & 0xFF) << 2);
                self.r[n] = bus.read32(addr)?;
            }
            0xE => self.r[n] = op as i8 as u32,
            0xF => self.exec_fpu(bus, op)?,
            _ => unreachable!(),
        }
        Ok(())
    }

    fn exec_c<B: Bus>(&mut self, bus: &mut B, op: u32) -> Result<(), Fault> {
        let imm = op & 0xFF;
        let r0 = self.r[0];
        let gbr_r0 = self.gbr.wrapping_add(r0);
        match (op >> 8) & 15 {
            0x0 => bus.write8(self.gbr.wrapping_add(imm), r0 as u8)?,
            0x1 => bus.write16(self.gbr.wrapping_add(imm << 1), r0 as u16)?,
            0x2 => bus.write32(self.gbr.wrapping_add(imm << 2), r0)?,
            0x3 => {
                self.not_in_slot()?;
                self.tra = imm << 2;
                return Err(Fault { code: 0x160, offset: 0x100, tea: None, resume: true });
            }
            0x4 => self.r[0] = bus.read8(self.gbr.wrapping_add(imm))? as i8 as u32,
            0x5 => self.r[0] = bus.read16(self.gbr.wrapping_add(imm << 1))? as i16 as u32,
            0x6 => self.r[0] = bus.read32(self.gbr.wrapping_add(imm << 2))?,
            0x7 => {
                self.not_in_slot()?;
                self.r[0] = (self.pc & !3).wrapping_add(4).wrapping_add(imm << 2);
            }
            0x8 => self.set_t(r0 & imm == 0),
            0x9 => self.r[0] = r0 & imm,
            0xA => self.r[0] = r0 ^ imm,
            0xB => self.r[0] = r0 | imm,
            0xC => {
                let v = bus.read8(gbr_r0)?;
                self.set_t(v as u32 & imm == 0);
            }
            0xD => {
                let v = bus.read8(gbr_r0)?;
                bus.write8(gbr_r0, v & imm as u8)?;
            }
            0xE => {
                let v = bus.read8(gbr_r0)?;
                bus.write8(gbr_r0, v ^ imm as u8)?;
            }
            _ => {
                let v = bus.read8(gbr_r0)?;
                bus.write8(gbr_r0, v | imm as u8)?;
            }
        }
        Ok(())
    }

    /// The 0x4 group: shifts and rotates, and loads and stores of the system and control registers.
    fn exec4<B: Bus>(&mut self, bus: &mut B, op: u32, n: usize, m: usize) -> Result<(), Fault> {
        let rn = self.r[n];
        let rm = self.r[m];
        match op & 0xFF {
            0x00 => {
                self.set_t(rn >> 31 != 0);
                self.r[n] = rn << 1;
            }
            0x20 => {
                self.set_t(rn >> 31 != 0);
                self.r[n] = rn << 1;
            }
            0x01 => {
                self.set_t(rn & 1 != 0);
                self.r[n] = rn >> 1;
            }
            0x21 => {
                self.set_t(rn & 1 != 0);
                self.r[n] = ((rn as i32) >> 1) as u32;
            }
            0x04 => {
                self.set_t(rn >> 31 != 0);
                self.r[n] = rn.rotate_left(1);
            }
            0x05 => {
                self.set_t(rn & 1 != 0);
                self.r[n] = rn.rotate_right(1);
            }
            0x24 => {
                let t = self.t();
                self.set_t(rn >> 31 != 0);
                self.r[n] = (rn << 1) | t;
            }
            0x25 => {
                let t = self.t();
                self.set_t(rn & 1 != 0);
                self.r[n] = (rn >> 1) | (t << 31);
            }
            0x08 => self.r[n] = rn << 2,
            0x18 => self.r[n] = rn << 8,
            0x28 => self.r[n] = rn << 16,
            0x09 => self.r[n] = rn >> 2,
            0x19 => self.r[n] = rn >> 8,
            0x29 => self.r[n] = rn >> 16,
            0x10 => {
                self.r[n] = rn.wrapping_sub(1);
                self.set_t(rn == 1);
            }
            0x11 => self.set_t(rn as i32 >= 0),
            0x15 => self.set_t(rn as i32 > 0),
            0x1B => {
                let v = bus.read8(rn)?;
                bus.write8(rn, v | 0x80)?;
                self.set_t(v == 0);
            }
            0x0B | 0x2B => {
                self.not_in_slot()?;
                if op & 0xFF == 0x0B {
                    self.pr = self.pc.wrapping_add(4);
                }
                self.delayed_branch(rn);
            }
            // STS.L
            0x02 => self.push(bus, n, self.mach)?,
            0x12 => self.push(bus, n, self.macl)?,
            0x22 => self.push(bus, n, self.pr)?,
            0x52 => {
                self.fpu_enabled()?;
                self.push(bus, n, self.fpul)?
            }
            0x62 => {
                self.fpu_enabled()?;
                self.push(bus, n, self.fpscr)?
            }
            // LDS.L
            0x06 => self.mach = self.pop(bus, n)?,
            0x16 => self.macl = self.pop(bus, n)?,
            0x26 => self.pr = self.pop(bus, n)?,
            0x56 => {
                self.fpu_enabled()?;
                self.fpul = self.pop(bus, n)?
            }
            0x66 => {
                self.fpu_enabled()?;
                let v = self.pop(bus, n)?;
                self.set_fpscr(v);
            }
            // LDS
            0x0A => self.mach = rn,
            0x1A => self.macl = rn,
            0x2A => self.pr = rn,
            0x5A => {
                self.fpu_enabled()?;
                self.fpul = rn
            }
            0x6A => {
                self.fpu_enabled()?;
                self.set_fpscr(rn)
            }
            // STC.L
            0x03 => {
                self.privileged()?;
                self.push(bus, n, self.sr)?
            }
            0x13 => self.push(bus, n, self.gbr)?,
            0x23 => {
                self.privileged()?;
                self.push(bus, n, self.vbr)?
            }
            0x33 => {
                self.privileged()?;
                self.push(bus, n, self.ssr)?
            }
            0x43 => {
                self.privileged()?;
                self.push(bus, n, self.spc)?
            }
            0x32 => {
                self.privileged()?;
                self.push(bus, n, self.sgr)?
            }
            0xF2 => {
                self.privileged()?;
                self.push(bus, n, self.dbr)?
            }
            0x83 | 0x93 | 0xA3 | 0xB3 | 0xC3 | 0xD3 | 0xE3 | 0xF3 => {
                self.privileged()?;
                self.push(bus, n, self.r_bank[m & 7])?
            }
            // LDC.L
            0x07 => {
                self.privileged()?;
                let v = self.pop(bus, n)?;
                self.set_sr(v);
            }
            0x17 => self.gbr = self.pop(bus, n)?,
            0x27 => {
                self.privileged()?;
                self.vbr = self.pop(bus, n)?
            }
            0x37 => {
                self.privileged()?;
                self.ssr = self.pop(bus, n)?
            }
            0x47 => {
                self.privileged()?;
                self.spc = self.pop(bus, n)?
            }
            0xF6 => {
                self.privileged()?;
                self.dbr = self.pop(bus, n)?
            }
            0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7 => {
                self.privileged()?;
                let v = self.pop(bus, n)?;
                self.r_bank[m & 7] = v;
            }
            // LDC
            0x0E => {
                self.privileged()?;
                self.set_sr(rn);
            }
            0x1E => self.gbr = rn,
            0x2E => {
                self.privileged()?;
                self.vbr = rn
            }
            0x3E => {
                self.privileged()?;
                self.ssr = rn
            }
            0x4E => {
                self.privileged()?;
                self.spc = rn
            }
            0xFA => {
                self.privileged()?;
                self.dbr = rn
            }
            0x8E | 0x9E | 0xAE | 0xBE | 0xCE | 0xDE | 0xEE | 0xFE => {
                self.privileged()?;
                self.r_bank[m & 7] = rn;
            }
            _ => match op & 15 {
                0xC => {
                    // SHAD
                    let s = rm as i32;
                    self.r[n] = if s >= 0 {
                        rn << (s & 31)
                    } else if s & 31 == 0 {
                        ((rn as i32) >> 31) as u32
                    } else {
                        ((rn as i32) >> (32 - (s & 31))) as u32
                    };
                }
                0xD => {
                    // SHLD
                    let s = rm as i32;
                    self.r[n] = if s >= 0 {
                        rn << (s & 31)
                    } else if s & 31 == 0 {
                        0
                    } else {
                        rn >> (32 - (s & 31))
                    };
                }
                0xF => self.mac_w(bus, n, m)?,
                _ => return Err(self.illegal()),
            },
        }
        Ok(())
    }

    fn div1(&mut self, n: usize, m: usize) {
        let old_q = self.sr & SR_Q != 0;
        let mflag = self.sr & SR_M != 0;
        let q = self.r[n] >> 31 != 0;
        let rn = (self.r[n] << 1) | self.t();
        self.r[n] = rn;
        // With Rm the same register as Rn, the divisor is the shifted value.
        let rm = self.r[m];
        // Subtract when Q and M agree, add when they differ; the carry or borrow of that decides the new Q.
        let (result, carry) = if old_q == mflag {
            let v = rn.wrapping_sub(rm);
            (v, v > rn)
        } else {
            let v = rn.wrapping_add(rm);
            (v, v < rn)
        };
        let q = carry ^ q ^ mflag;
        self.r[n] = result;
        self.sr = (self.sr & !SR_Q) | ((q as u32) << 8);
        self.set_t(q == mflag);
    }

    fn mac_l<B: Bus>(&mut self, bus: &mut B, n: usize, m: usize) -> Result<(), Fault> {
        let a = bus.read32(self.r[n])? as i32 as i64;
        self.r[n] = self.r[n].wrapping_add(4);
        let b = bus.read32(self.r[m])? as i32 as i64;
        self.r[m] = self.r[m].wrapping_add(4);
        let mac = ((self.mach as u64) << 32 | self.macl as u64) as i64;
        let mut sum = mac as i128 + (a * b) as i128;
        if self.sr & SR_S != 0 {
            sum = sum.clamp(-(1 << 47), (1 << 47) - 1);
        }
        let sum = sum as i64 as u64;
        self.mach = (sum >> 32) as u32;
        self.macl = sum as u32;
        Ok(())
    }

    fn mac_w<B: Bus>(&mut self, bus: &mut B, n: usize, m: usize) -> Result<(), Fault> {
        let a = bus.read16(self.r[n])? as i16 as i64;
        self.r[n] = self.r[n].wrapping_add(2);
        let b = bus.read16(self.r[m])? as i16 as i64;
        self.r[m] = self.r[m].wrapping_add(2);
        let product = a * b;
        if self.sr & SR_S != 0 {
            let sum = self.macl as i32 as i64 + product;
            if sum > i32::MAX as i64 {
                self.mach |= 1;
                self.macl = i32::MAX as u32;
            } else if sum < i32::MIN as i64 {
                self.mach |= 1;
                self.macl = i32::MIN as u32;
            } else {
                self.macl = sum as u32;
            }
        } else {
            let mac = ((self.mach as u64) << 32 | self.macl as u64) as i64;
            let sum = mac.wrapping_add(product) as u64;
            self.mach = (sum >> 32) as u32;
            self.macl = sum as u32;
        }
        Ok(())
    }
}

savestate::state!(Sh4 {
    r, r_bank, pc, pr, gbr, vbr, ssr, spc, sgr, dbr, mach, macl, sr, fpscr, fpul, fp, tra, expevt,
    intevt, tea, delay, in_slot, next_pc, restore_sr, sleeping, relaxed,
});
