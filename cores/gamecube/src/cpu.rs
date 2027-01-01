//! Reference interpreter for the integer subset of the Gekko ISA.
//!
//! Instruction semantics follow IBM's Gekko User's Manual, chapter 12.
//! Memory is coherent and uses direct console mappings; BATs and segment
//! registers are retained, but address translation and privilege enforcement
//! are not implemented. System calls have exception entry/return state; guest
//! traps and unsupported instructions are reported at the faulting instruction.

use crate::memory::{Memory, MemoryError};
use std::fmt;

pub const XER_SO: u32 = 1 << 31;
pub const XER_OV: u32 = 1 << 30;
pub const XER_CA: u32 = 1 << 29;
pub const MSR_EE: u32 = 1 << 15;
pub const MSR_FP: u32 = 1 << 13;
const MSR_SAVE_MASK: u32 = 0x87c0_ffff;
pub const SPR_DSISR: usize = 18;
pub const SPR_DAR: usize = 19;
pub const SPR_DEC: usize = 22;
pub const SPR_SRR0: usize = 26;
pub const SPR_SRR1: usize = 27;
pub const SPR_GQR0: usize = 912;

/// The registers in C layout: the JIT's code reaches them at fixed offsets.
#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Cpu {
    pub gpr: [u32; 32],
    pub pc: u32,
    pub lr: u32,
    pub ctr: u32,
    pub cr: u32,
    pub xer: u32,
    pub msr: u32,
    pub time_base: u64,
    /// CPU clocks accumulated toward the next bus/4 time-base tick (0..12).
    pub time_base_phase: u8,
    /// Counts what invalidates the instruction cache (icbi, HID0's flash invalidation, a state
    /// loaded): translated blocks compare their source with RAM again after it. Host state.
    pub code_epoch: crate::memory::Host<u32>,
    /// XER/LR/CTR, TB aliases and PVR are provided by their authoritative
    /// fields through read_spr/write_spr. Other SPR storage is indexed by number.
    pub spr: [u32; 1024],
    pub segment: [u32; 16],
    pub decrementer_pending: bool,
    /// Physical 32-byte reservation granule, or none. External DMA clears it.
    pub reservation: Option<u32>,
}

impl Default for Cpu {
    fn default() -> Self {
        Self {
            gpr: [0; 32],
            pc: 0,
            lr: 0,
            ctr: 0,
            cr: 0,
            xer: 0,
            msr: 0,
            time_base: 0,
            time_base_phase: 0,
            code_epoch: Default::default(),
            spr: [0; 1024],
            segment: [0; 16],
            decrementer_pending: false,
            reservation: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuError {
    Memory { pc: u32, source: MemoryError },
    UnsupportedInstruction { pc: u32, instruction: u32 },
    UnsupportedSpr { pc: u32, spr: u16 },
    InvalidInstruction { pc: u32, instruction: u32 },
    Trap { pc: u32, instruction: u32 },
}

impl fmt::Display for CpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory { pc, source } => write!(f, "CPU at {pc:#010x}: {source}"),
            Self::UnsupportedInstruction { pc, instruction } => {
                write!(
                    f,
                    "unsupported instruction {instruction:#010x} at {pc:#010x}"
                )
            }
            Self::UnsupportedSpr { pc, spr } => write!(f, "unsupported SPR {spr} at {pc:#010x}"),
            Self::InvalidInstruction { pc, instruction } => {
                write!(f, "invalid instruction {instruction:#010x} at {pc:#010x}")
            }
            Self::Trap { pc, instruction } => {
                write!(f, "guest trap {instruction:#010x} at {pc:#010x}")
            }
        }
    }
}

impl std::error::Error for CpuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl Cpu {
    /// Clocks before the decrementer can go below zero.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn quiet_clocks(&self) -> u64 {
        u64::from(self.spr[SPR_DEC]) * 12
    }

    /// Advance the architectural time base and DEC at bus/4 = CPU/12.
    /// The caller supplies emulated clocks; this does not model cache timings.
    /// DEC interrupts are latched independently of MSR.EE for the scheduler.
    pub fn tick(&mut self, cycles: u64) {
        let remainder = cycles % 12 + u64::from(self.time_base_phase);
        let ticks = cycles / 12 + remainder / 12;
        self.time_base_phase = (remainder % 12) as u8;
        self.time_base = self.time_base.wrapping_add(ticks);
        if ticks > u64::from(self.spr[SPR_DEC]) {
            self.decrementer_pending = true;
        }
        self.spr[SPR_DEC] = self.spr[SPR_DEC].wrapping_sub(ticks as u32);
    }

    /// Enter a normal exception (vector is the low offset, such as 0x500).
    /// This preserves the state needed by rfi and leaves interrupt priorities
    /// and device acknowledgement to the machine scheduler.
    /// Hands the address translation registers (SDR1, the segment registers, the data BATs) to
    /// the memory, which translates data addresses with them.
    pub fn sync_mmu(&self, memory: &mut Memory) {
        memory.mmu.sdr1 = self.spr[25];
        memory.mmu.segments = self.segment;
        memory.mmu.dbats.copy_from_slice(&self.spr[536..544]);
    }

    pub fn exception(&mut self, vector: u32, return_address: u32, flags: u32) {
        self.spr[SPR_SRR0] = return_address;
        self.spr[SPR_SRR1] = (self.msr & MSR_SAVE_MASK) | flags;
        let prefix = if self.msr & 0x40 != 0 { 0xfff0_0000 } else { 0 };
        self.msr = (self.msr & !0x0004_ef37) | ((self.msr >> 16) & 1);
        self.pc = prefix | vector;
    }

    /// A locked-cache DMA as DMAU (922) and DMAL (923) describe it: memory
    /// and cache addresses, a length in 32-byte blocks (0 is 128), and the
    /// direction (DMAL bit 4: memory to cache).
    fn locked_cache_dma(&self, memory: &mut Memory) -> Result<(), MemoryError> {
        let (upper, lower) = (self.spr[922], self.spr[923]);
        let blocks = ((upper & 31) << 2) | ((lower >> 2) & 3);
        let length = if blocks == 0 { 128 * 32 } else { blocks as usize * 32 };
        let (memory_address, cache_address) = (upper & !31, lower & !31);
        if lower & 0x10 != 0 {
            let bytes = memory.read_bytes(memory_address, length)?.to_vec();
            memory.write_bytes(cache_address, &bytes)
        } else {
            let bytes = memory.read_bytes(cache_address, length)?.to_vec();
            memory.write_bytes(memory_address, &bytes)
        }
    }

    pub fn read_spr(&self, number: u16) -> Result<u32, CpuError> {
        Ok(match number {
            1 => self.xer,
            8 => self.lr,
            9 => self.ctr,
            268 => self.time_base as u32,
            269 => (self.time_base >> 32) as u32,
            // Gekko 2.4e retail HW2 (also listed by Dolphin ResetRegisters).
            287 => 0x0008_3214,
            284 | 285 => {
                return Err(CpuError::UnsupportedSpr {
                    pc: self.pc,
                    spr: number,
                });
            }
            0..=1023 => self.spr[number as usize],
            _ => {
                return Err(CpuError::UnsupportedSpr {
                    pc: self.pc,
                    spr: number,
                });
            }
        })
    }

    /// Retain system SPR state. BAT/SDR1/HID writes do not enable an MMU or
    /// cache in this direct-mapped coherent interpreter.
    pub fn write_spr(&mut self, number: u16, value: u32) -> Result<(), CpuError> {
        match number {
            // Gekko implements XER[16..23] for POWER lscbx emulation.
            1 => self.xer = value & 0xe000_ff7f,
            8 => self.lr = value,
            9 => self.ctr = value,
            22 => {
                if self.spr[SPR_DEC] & 0x8000_0000 == 0 && value & 0x8000_0000 != 0 {
                    self.decrementer_pending = true;
                }
                self.spr[SPR_DEC] = value;
            }
            268 | 269 | 287 => {
                return Err(CpuError::UnsupportedSpr {
                    pc: self.pc,
                    spr: number,
                });
            }
            284 => self.time_base = (self.time_base & 0xffff_ffff_0000_0000) | u64::from(value),
            285 => self.time_base = (self.time_base & 0xffff_ffff) | (u64::from(value) << 32),
            // HID0 flash invalidation completes when its cache is enabled.
            1008 => {
                let clear = if value & 0x8000 != 0 { 0x800 } else { 0 }
                    | if value & 0x4000 != 0 { 0x400 } else { 0 };
                if value & 0x800 != 0 {
                    self.code_epoch.set(self.code_epoch.get().wrapping_add(1));
                }
                self.spr[1008] = value & !clear;
            }
            1009 => self.spr[1009] = value & 0xf800_0000,
            // HID2 DMA queue length is read-only; its other lower-half
            // control bits are retained while no cache DMA engine is present.
            920 => self.spr[920] = (value & 0xf0ff_0000) | (self.spr[920] & 0x0f00_0000),
            0..=1023 => self.spr[number as usize] = value,
            _ => {
                return Err(CpuError::UnsupportedSpr {
                    pc: self.pc,
                    spr: number,
                });
            }
        }
        Ok(())
    }

    /// Execute one instruction. The PC stays at the faulting instruction on error.
    pub fn step(&mut self, memory: &mut Memory) -> Result<(), CpuError> {
        let pc = self.pc;
        if pc & 3 != 0 {
            return Err(CpuError::Memory { pc, source: MemoryError::Unaligned { address: pc, alignment: 4 } });
        }
        let instruction = memory.read_u32(pc).map_err(|source| CpuError::Memory { pc, source })?;
        self.execute(memory, instruction)
    }

    /// Execute `instruction`, already fetched from the PC: the integer instructions games run
    /// most here, each decoding only its own fields, the others in `execute_general`, whose
    /// decoding of every field before its jump table costs more than most instructions do.
    #[inline]
    pub fn execute(&mut self, memory: &mut Memory, instruction: u32) -> Result<(), CpuError> {
        let pc = self.pc;
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let simm = instruction as i16 as i32 as u32;
        let base = || if a == 0 { 0 } else { self.gpr[a] };
        let fault = |source| CpuError::Memory { pc, source };
        let mut next = pc.wrapping_add(4);
        match instruction >> 26 {
            14 => self.gpr[d] = base().wrapping_add(simm),
            15 => self.gpr[d] = base().wrapping_add(simm << 16),
            32 => self.gpr[d] = memory.read_u32(base().wrapping_add(simm)).map_err(fault)?,
            34 => self.gpr[d] = u32::from(memory.read_u8(base().wrapping_add(simm)).map_err(fault)?),
            40 => self.gpr[d] = u32::from(memory.read_u16(base().wrapping_add(simm)).map_err(fault)?),
            36 => memory.write_u32(base().wrapping_add(simm), self.gpr[d]).map_err(fault)?,
            38 => memory.write_u8(base().wrapping_add(simm), self.gpr[d] as u8).map_err(fault)?,
            44 => memory.write_u16(base().wrapping_add(simm), self.gpr[d] as u16).map_err(fault)?,
            // The L bit (64-bit compares) is invalid on the Gekko: the general path says so.
            10 if instruction & 0x0060_0000 == 0 => self.compare((d >> 2) as u32, self.gpr[a], instruction & 0xffff, false),
            11 if instruction & 0x0060_0000 == 0 => self.compare((d >> 2) as u32, self.gpr[a], simm, true),
            16 => {
                if self.branch_condition(d as u32, a as u32, true) {
                    let displacement = simm & !3;
                    next = if instruction & 2 != 0 { displacement } else { pc.wrapping_add(displacement) };
                }
                if instruction & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
            }
            18 => {
                let displacement = (((instruction & 0x03ff_fffc) as i32) << 6 >> 6) as u32;
                next = if instruction & 2 != 0 { displacement } else { pc.wrapping_add(displacement) };
                if instruction & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
            }
            21 => {
                let mask = rotate_mask((instruction >> 6) & 31, (instruction >> 1) & 31);
                self.gpr[a] = self.gpr[d].rotate_left((instruction >> 11) & 31) & mask;
                if instruction & 1 != 0 {
                    self.record(self.gpr[a]);
                }
            }
            24 => self.gpr[a] = self.gpr[d] | (instruction & 0xffff),
            25 => self.gpr[a] = self.gpr[d] | (instruction << 16),
            // lwzu and stwu; the forms without a base register (or loading into it) are invalid.
            33 if a != 0 && a != d => {
                let address = self.gpr[a].wrapping_add(simm);
                self.gpr[d] = memory.read_u32(address).map_err(fault)?;
                self.gpr[a] = address;
            }
            37 if a != 0 => {
                let address = self.gpr[a].wrapping_add(simm);
                memory.write_u32(address, self.gpr[d]).map_err(fault)?;
                self.gpr[a] = address;
            }
            // bclr, without the bits the Gekko reserves.
            19 if (instruction >> 1) & 1023 == 16 && instruction & 0xf800 == 0 => {
                let target = self.lr & !3;
                if self.branch_condition(d as u32, a as u32, true) {
                    next = target;
                }
                if instruction & 1 != 0 {
                    self.lr = pc.wrapping_add(4);
                }
            }
            31 => {
                let b = ((instruction >> 11) & 31) as usize;
                match (instruction >> 1) & 1023 {
                    // cmp and cmpl (the L bit and Rc are invalid on the Gekko).
                    xo @ (0 | 32) if instruction & 0x0060_0001 == 0 => {
                        self.compare((d >> 2) as u32, self.gpr[a], self.gpr[b], xo == 0)
                    }
                    // add without OE, and or (mr).
                    266 => {
                        let value = self.gpr[a].wrapping_add(self.gpr[b]);
                        self.gpr[d] = value;
                        if instruction & 1 != 0 {
                            self.record(value);
                        }
                    }
                    444 => {
                        let value = self.gpr[d] | self.gpr[b];
                        self.gpr[a] = value;
                        if instruction & 1 != 0 {
                            self.record(value);
                        }
                    }
                    _ => return self.execute_general(memory, instruction),
                }
            }
            _ => return self.execute_general(memory, instruction),
        }
        self.pc = next;
        Ok(())
    }

    /// Execute any other instruction (`execute`).
    fn execute_general(&mut self, memory: &mut Memory, instruction: u32) -> Result<(), CpuError> {
        let pc = self.pc;
        let mem_error = |source| CpuError::Memory { pc, source };
        let invalid = || CpuError::InvalidInstruction { pc, instruction };
        let unsupported = || CpuError::UnsupportedInstruction { pc, instruction };
        let op = instruction >> 26;
        let d = ((instruction >> 21) & 31) as usize;
        let a = ((instruction >> 16) & 31) as usize;
        let b = ((instruction >> 11) & 31) as usize;
        let simm = instruction as i16 as i32 as u32;
        let uimm = instruction & 0xffff;
        let ra = self.gpr[a];
        let rb = self.gpr[b];
        let rs = self.gpr[d];
        let base = if a == 0 { 0 } else { ra };
        let rc = instruction & 1 != 0;
        let mut next = pc.wrapping_add(4);
        match op {
            3 => {
                if trap_condition(d as u32, ra, simm) {
                    return Err(CpuError::Trap { pc, instruction });
                }
            }
            7 => self.gpr[d] = ra.wrapping_mul(simm),
            8 => {
                let (value, carry) = add_with_carry(!ra, simm, true);
                self.gpr[d] = value;
                self.carry(carry);
            }
            10 | 11 => {
                // Gekko is 32-bit; the L bit selecting 64-bit compares is invalid.
                if instruction & 0x0060_0000 != 0 {
                    return Err(invalid());
                }
                self.compare(
                    (d >> 2) as u32,
                    ra,
                    if op == 10 { uimm } else { simm },
                    op == 11,
                );
            }
            12 | 13 => {
                let (value, carry) = add_with_carry(ra, simm, false);
                self.gpr[d] = value;
                self.carry(carry);
                if op == 13 {
                    self.record(value);
                }
            }
            // 14, 15 (addi, addis), 16 and 18 (bc, b) run in `execute`.
            17 if instruction == 0x4400_0002 => {
                self.exception(0xc00, next, 0);
                return Ok(());
            }
            19 => match (instruction >> 1) & 1023 {
                0 => {
                    if rc || instruction & 0x0063_f800 != 0 {
                        return Err(invalid());
                    }
                    let field = (instruction >> 18) & 7;
                    self.set_cr_field((instruction >> 23) & 7, (self.cr >> (28 - 4 * field)) & 15);
                }
                16 | 528 => {
                    // Gekko reserves the five bits between BI and the opcode.
                    if instruction & 0x0000_f800 != 0 {
                        return Err(invalid());
                    }
                    let ctr_branch = (instruction >> 1) & 1023 == 528;
                    if ctr_branch && d & 4 == 0 {
                        return Err(invalid());
                    }
                    let target = if ctr_branch { self.ctr } else { self.lr } & !3;
                    if self.branch_condition(d as u32, a as u32, !ctr_branch) {
                        next = target;
                    }
                    if rc {
                        self.lr = pc.wrapping_add(4);
                    }
                }
                33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => {
                    if rc {
                        return Err(invalid());
                    }
                    let left = self.cr_bit(a as u32);
                    let right = self.cr_bit(b as u32);
                    let value = match (instruction >> 1) & 1023 {
                        33 => !(left | right),
                        129 => left & !right,
                        193 => left ^ right,
                        225 => !(left & right),
                        257 => left & right,
                        289 => !(left ^ right),
                        417 => left | !right,
                        _ => left | right,
                    };
                    self.set_cr_bit(d as u32, value);
                }
                50 if instruction == 0x4c00_0064 => {
                    self.msr = ((self.msr & !MSR_SAVE_MASK) | (self.spr[SPR_SRR1] & MSR_SAVE_MASK))
                        & !(1 << 18);
                    next = self.spr[SPR_SRR0] & !3;
                }
                // Coherent interpreter memory already observes preceding accesses.
                150 if instruction == 0x4c00_012c => {}
                _ => return Err(unsupported()),
            },
            20 | 21 | 23 => {
                let shift = if op == 23 { rb & 31 } else { b as u32 };
                let mask = rotate_mask((instruction >> 6) & 31, (instruction >> 1) & 31);
                let value = rs.rotate_left(shift) & mask;
                self.gpr[a] = if op == 20 {
                    value | (ra & !mask)
                } else {
                    value
                };
                if rc {
                    self.record(self.gpr[a]);
                }
            }
            24..=29 => {
                let immediate = if op & 1 != 0 { uimm << 16 } else { uimm };
                self.gpr[a] = match op {
                    24 | 25 => rs | immediate,
                    26 | 27 => rs ^ immediate,
                    _ => rs & immediate,
                };
                if op >= 28 {
                    self.record(self.gpr[a]);
                }
            }
            31 => {
                let xo = (instruction >> 1) & 1023;
                // XO-form arithmetic has a separate OE bit. It must not be
                // stripped from X-form instructions, whose opcode uses all 10 bits.
                let arithmetic = matches!(
                    xo & 511,
                    8 | 10 | 40 | 104 | 136 | 138 | 200 | 202 | 232 | 234 | 235 | 266 | 459 | 491
                );
                if arithmetic {
                    let oe = instruction & (1 << 10) != 0;
                    let carry_in = self.xer & XER_CA != 0;
                    let mut carry = None;
                    let exact: i64;
                    let value = match xo & 511 {
                        8 | 40 => {
                            exact = rb as i32 as i64 - ra as i32 as i64;
                            let (value, ca) = add_with_carry(!ra, rb, true);
                            if xo & 511 == 8 {
                                carry = Some(ca);
                            }
                            value
                        }
                        10 | 266 => {
                            exact = ra as i32 as i64 + rb as i32 as i64;
                            let (value, ca) = add_with_carry(ra, rb, false);
                            if xo & 511 == 10 {
                                carry = Some(ca);
                            }
                            value
                        }
                        104 => {
                            if b != 0 {
                                return Err(invalid());
                            }
                            exact = -(ra as i32 as i64);
                            ra.wrapping_neg()
                        }
                        136 => {
                            exact = rb as i32 as i64 - ra as i32 as i64 - i64::from(!carry_in);
                            let (value, ca) = add_with_carry(!ra, rb, carry_in);
                            carry = Some(ca);
                            value
                        }
                        138 => {
                            exact = ra as i32 as i64 + rb as i32 as i64 + i64::from(carry_in);
                            let (value, ca) = add_with_carry(ra, rb, carry_in);
                            carry = Some(ca);
                            value
                        }
                        200 | 232 => {
                            if b != 0 {
                                return Err(invalid());
                            }
                            let other = if xo & 511 == 232 { u32::MAX } else { 0 };
                            exact =
                                -(ra as i32 as i64) + other as i32 as i64 - i64::from(!carry_in);
                            let (value, ca) = add_with_carry(!ra, other, carry_in);
                            carry = Some(ca);
                            value
                        }
                        202 | 234 => {
                            if b != 0 {
                                return Err(invalid());
                            }
                            let other = if xo & 511 == 234 { u32::MAX } else { 0 };
                            exact = ra as i32 as i64 + other as i32 as i64 + i64::from(carry_in);
                            let (value, ca) = add_with_carry(ra, other, carry_in);
                            carry = Some(ca);
                            value
                        }
                        235 => {
                            exact = (ra as i32 as i64) * (rb as i32 as i64);
                            exact as u32
                        }
                        459 | 491 => {
                            let signed = xo & 511 == 491;
                            let overflow =
                                rb == 0 || (signed && ra == 0x8000_0000 && rb == u32::MAX);
                            if oe {
                                self.overflow(overflow);
                            }
                            // ISA leaves the quotient undefined on overflow; use
                            // zero deterministically, avoiding a host division trap.
                            let value = if overflow {
                                0
                            } else if signed {
                                ((ra as i32) / (rb as i32)) as u32
                            } else {
                                ra / rb
                            };
                            self.gpr[d] = value;
                            if rc {
                                self.record(value);
                            }
                            self.pc = next;
                            return Ok(());
                        }
                        _ => unreachable!(),
                    };
                    self.gpr[d] = value;
                    if let Some(ca) = carry {
                        self.carry(ca);
                    }
                    if oe {
                        self.overflow(exact < i32::MIN as i64 || exact > i32::MAX as i64);
                    }
                    if rc {
                        self.record(value);
                    }
                } else {
                    match xo {
                        4 => {
                            if rc {
                                return Err(invalid());
                            }
                            if trap_condition(d as u32, ra, rb) {
                                return Err(CpuError::Trap { pc, instruction });
                            }
                        }
                        0 | 32 => {
                            if instruction & 0x0060_0000 != 0 || rc {
                                return Err(invalid());
                            }
                            self.compare((d >> 2) as u32, ra, rb, xo == 0);
                        }
                        11 | 75 => {
                            self.gpr[d] = if xo == 11 {
                                ((ra as u64 * rb as u64) >> 32) as u32
                            } else {
                                (((ra as i32 as i64) * (rb as i32 as i64)) >> 32) as u32
                            };
                            if rc {
                                self.record(self.gpr[d]);
                            }
                        }
                        19 => {
                            if a != 0 || b != 0 || rc {
                                return Err(invalid());
                            }
                            self.gpr[d] = self.cr;
                        }
                        20 | 150 => {
                            if (xo == 20 && rc) || (xo == 150 && !rc) {
                                return Err(invalid());
                            }
                            let address = base.wrapping_add(rb);
                            if address & 3 != 0 {
                                return Err(mem_error(MemoryError::Unaligned {
                                    address,
                                    alignment: 4,
                                }));
                            }
                            if xo == 20 {
                                self.gpr[d] = memory.read_u32(address).map_err(mem_error)?;
                                self.reservation = Some(address & 0x1fff_ffe0);
                            } else {
                                // Gekko has a nonspecific CPU reservation: unlike
                                // several other PPC cores, stwcx does not compare
                                // its address with the lwarx address (IBM 3.3.3).
                                let success = self.reservation.take().is_some();
                                if success {
                                    memory.write_u32(address, rs).map_err(mem_error)?;
                                }
                                self.set_cr_field(
                                    0,
                                    if success { 2 } else { 0 } | (self.xer >> 31),
                                );
                            }
                        }
                        83 => {
                            if a != 0 || b != 0 || rc {
                                return Err(invalid());
                            }
                            self.gpr[d] = self.msr;
                        }
                        146 => {
                            if a != 0 || b != 0 || rc {
                                return Err(invalid());
                            }
                            self.msr = rs;
                        }
                        210 | 595 => {
                            if a >= 16 || b != 0 || rc {
                                return Err(invalid());
                            }
                            if xo == 210 {
                                self.segment[a] = rs;
                                self.sync_mmu(memory);
                            } else {
                                self.gpr[d] = self.segment[a];
                            }
                        }
                        242 | 659 => {
                            if a != 0 || rc {
                                return Err(invalid());
                            }
                            let segment = (rb >> 28) as usize;
                            if xo == 242 {
                                self.segment[segment] = rs;
                                self.sync_mmu(memory);
                            } else {
                                self.gpr[d] = self.segment[segment];
                            }
                        }
                        371 => {
                            if rc {
                                return Err(invalid());
                            }
                            let tbr =
                                (((instruction >> 16) & 31) | ((instruction >> 6) & 0x3e0)) as u16;
                            if !matches!(tbr, 268 | 269) {
                                return Err(CpuError::UnsupportedSpr { pc, spr: tbr });
                            }
                            self.gpr[d] = self.read_spr(tbr)?;
                        }
                        23 | 55 | 87 | 119 | 279 | 311 | 343 | 375 | 534 | 790 => {
                            if rc {
                                return Err(invalid());
                            }
                            let update = matches!(xo, 55 | 119 | 311 | 375);
                            if update && (a == 0 || a == d) {
                                return Err(invalid());
                            }
                            let address = base.wrapping_add(rb);
                            let value = match xo {
                                23 | 55 => memory.read_u32(address).map_err(mem_error)?,
                                87 | 119 => memory.read_u8(address).map_err(mem_error)? as u32,
                                279 | 311 => memory.read_u16(address).map_err(mem_error)? as u32,
                                343 | 375 => memory.read_u16(address).map_err(mem_error)? as i16
                                    as i32 as u32,
                                534 => memory.read_u32(address).map_err(mem_error)?.swap_bytes(),
                                _ => {
                                    memory.read_u16(address).map_err(mem_error)?.swap_bytes() as u32
                                }
                            };
                            self.gpr[d] = value;
                            if update {
                                self.gpr[a] = address;
                            }
                        }
                        24 | 26 | 28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 | 536 | 792 | 824
                        | 922 | 954 => {
                            let shift = rb & 63;
                            let value = match xo {
                                24 => {
                                    if shift < 32 {
                                        rs << shift
                                    } else {
                                        0
                                    }
                                }
                                26 => {
                                    if b != 0 {
                                        return Err(invalid());
                                    }
                                    rs.leading_zeros()
                                }
                                28 => rs & rb,
                                60 => rs & !rb,
                                124 => !(rs | rb),
                                284 => !(rs ^ rb),
                                316 => rs ^ rb,
                                412 => rs | !rb,
                                444 => rs | rb,
                                476 => !(rs & rb),
                                536 => {
                                    if shift < 32 {
                                        rs >> shift
                                    } else {
                                        0
                                    }
                                }
                                792 | 824 => {
                                    let amount = if xo == 824 { b as u32 } else { shift };
                                    self.carry(
                                        (rs as i32) < 0
                                            && if amount >= 32 {
                                                true
                                            } else if amount == 0 {
                                                false
                                            } else {
                                                rs & ((1u32 << amount) - 1) != 0
                                            },
                                    );
                                    ((rs as i32) >> amount.min(31)) as u32
                                }
                                922 => {
                                    if b != 0 {
                                        return Err(invalid());
                                    }
                                    rs as i16 as i32 as u32
                                }
                                954 => {
                                    if b != 0 {
                                        return Err(invalid());
                                    }
                                    rs as i8 as i32 as u32
                                }
                                _ => unreachable!(),
                            };
                            self.gpr[a] = value;
                            if rc {
                                self.record(value);
                            }
                        }
                        144 => {
                            if instruction & 0x0010_0801 != 0 {
                                return Err(invalid());
                            }
                            let fields = (instruction >> 12) & 255;
                            for field in 0..8 {
                                if fields & (0x80 >> field) != 0 {
                                    self.set_cr_field(field, (rs >> (28 - 4 * field)) & 15);
                                }
                            }
                        }
                        151 | 183 | 215 | 247 | 407 | 439 | 662 | 918 => {
                            if rc {
                                return Err(invalid());
                            }
                            let update = matches!(xo, 183 | 247 | 439);
                            if update && a == 0 {
                                return Err(invalid());
                            }
                            let address = base.wrapping_add(rb);
                            match xo {
                                151 | 183 => memory.write_u32(address, rs),
                                215 | 247 => memory.write_u8(address, rs as u8),
                                407 | 439 => memory.write_u16(address, rs as u16),
                                662 => memory.write_u32(address, rs.swap_bytes()),
                                _ => memory.write_u16(address, (rs as u16).swap_bytes()),
                            }
                            .map_err(mem_error)?;
                            if update {
                                self.gpr[a] = address;
                            }
                        }
                        339 | 467 => {
                            if rc {
                                return Err(invalid());
                            }
                            let spr =
                                (((instruction >> 16) & 31) | ((instruction >> 6) & 0x3e0)) as u16;
                            if xo == 339 {
                                self.gpr[d] = self.read_spr(spr)?;
                                // WPAR's low bit says the write-gather pipe
                                // holds bytes; games wait for it to clear,
                                // and here it always has (as in Dolphin).
                                if spr == 921 {
                                    self.gpr[d] &= !1;
                                }
                            } else {
                                self.write_spr(spr, rs)?;
                                if spr == 25 || (536..544).contains(&spr) {
                                    self.sync_mmu(memory);
                                }
                                // Writing WPAR empties the write-gather pipe:
                                // GXResetWriteGatherPipe drops its padding
                                // before a display list is built.
                                if spr == 921 {
                                    memory.devices.reset_gather_pipe();
                                }
                                // DMAL with its trigger bit moves 32-byte
                                // blocks between RAM and the locked cache
                                // (THP's JPEG decoder uses it), at once.
                                if spr == 923 && rs & 2 != 0 {
                                    self.locked_cache_dma(memory).map_err(mem_error)?;
                                    self.spr[923] &= !2;
                                }
                            }
                        }
                        512 => {
                            if instruction & 0x007f_f801 != 0 {
                                return Err(invalid());
                            }
                            self.set_cr_field((instruction >> 23) & 7, self.xer >> 28);
                            self.xer &= 0x0fff_ffff;
                        }
                        533 | 597 | 661 | 725 => {
                            if rc {
                                return Err(invalid());
                            }
                            let indexed = matches!(xo, 533 | 661);
                            let load = matches!(xo, 533 | 597);
                            let count = if indexed {
                                (self.xer & 127) as usize
                            } else if b == 0 {
                                32
                            } else {
                                b
                            };
                            let address = if indexed { base.wrapping_add(rb) } else { base };
                            let registers = count.div_ceil(4);
                            if load
                                && ((indexed && (d == a || d == b))
                                    || (0..registers).any(|n| {
                                        let register = (d + n) & 31;
                                        register == a || (indexed && register == b)
                                    }))
                            {
                                return Err(invalid());
                            }
                            // Misaligned strings crossing a page need the guest
                            // alignment handler. Within a page bytes are packed
                            // left-to-right, and GPR indices wrap at r31.
                            if address & 3 != 0 && (address as usize & 4095) + count > 4096 {
                                return Err(mem_error(MemoryError::Unaligned {
                                    address,
                                    alignment: 4,
                                }));
                            }
                            let mut bytes = [0; 128];
                            if load {
                                for (index, byte) in bytes[..count].iter_mut().enumerate() {
                                    *byte = memory
                                        .read_u8(address.wrapping_add(index as u32))
                                        .map_err(mem_error)?;
                                }
                                for index in 0..registers {
                                    self.gpr[(d + index) & 31] = 0;
                                }
                                for (index, byte) in bytes[..count].iter().enumerate() {
                                    self.gpr[(d + index / 4) & 31] |=
                                        u32::from(*byte) << (24 - 8 * (index & 3));
                                }
                            } else if count != 0 {
                                for (index, byte) in bytes[..count].iter_mut().enumerate() {
                                    *byte = (self.gpr[(d + index / 4) & 31]
                                        >> (24 - 8 * (index & 3)))
                                        as u8;
                                }
                                memory
                                    .write_bytes(address, &bytes[..count])
                                    .map_err(mem_error)?;
                            }
                        }
                        // Synchronization is immediate in the coherent, single CPU model.
                        598 if instruction == 0x7c00_04ac => {}
                        854 if instruction == 0x7c00_06ac => {}
                        // Cache lines are coherent and address translation is
                        // direct, so these operations have no additional state.
                        54 | 86 | 246 | 278 | 470 => {
                            if d != 0 || rc {
                                return Err(invalid());
                            }
                        }
                        982 => {
                            if d != 0 || rc {
                                return Err(invalid());
                            }
                            self.code_epoch.set(self.code_epoch.get().wrapping_add(1));
                        }
                        306 => {
                            if d != 0 || a != 0 || rc {
                                return Err(invalid());
                            }
                        }
                        566 if instruction == 0x7c00_046c => {}
                        1014 => {
                            if d != 0 || rc {
                                return Err(invalid());
                            }
                            let address = base.wrapping_add(rb) & !31;
                            memory.fill(address, 32, 0).map_err(mem_error)?;
                        }
                        _ => return Err(unsupported()),
                    }
                }
            }
            32..=45 => {
                let update = op & 1 != 0;
                let load = matches!(op, 32..=35 | 40..=43);
                if update && (a == 0 || (load && a == d)) {
                    return Err(invalid());
                }
                let address = base.wrapping_add(simm);
                if load {
                    self.gpr[d] = match op {
                        32 | 33 => memory.read_u32(address).map_err(mem_error)?,
                        34 | 35 => memory.read_u8(address).map_err(mem_error)? as u32,
                        40 | 41 => memory.read_u16(address).map_err(mem_error)? as u32,
                        _ => memory.read_u16(address).map_err(mem_error)? as i16 as i32 as u32,
                    };
                } else {
                    match op {
                        36 | 37 => memory.write_u32(address, rs),
                        38 | 39 => memory.write_u8(address, rs as u8),
                        _ => memory.write_u16(address, rs as u16),
                    }
                    .map_err(mem_error)?;
                }
                if update {
                    self.gpr[a] = address;
                }
            }
            46 | 47 => {
                // rA in the loaded range is an invalid lmw form, including
                // rA=rD=0 (IBM Gekko manual, chapter 12, lmw).
                if op == 46 && a >= d {
                    return Err(invalid());
                }
                let address = base.wrapping_add(simm);
                if address & 3 != 0 {
                    return Err(mem_error(MemoryError::Unaligned {
                        address,
                        alignment: 4,
                    }));
                }
                let mut words = [0; 32];
                // Preflight all RAM words so a bad range cannot partially load
                // registers or partially store memory. MMIO is not mapped yet.
                for (index, word) in words[d..].iter_mut().enumerate() {
                    *word = memory
                        .read_u32(address.wrapping_add(index as u32 * 4))
                        .map_err(mem_error)?;
                }
                if op == 46 {
                    self.gpr[d..].copy_from_slice(&words[d..]);
                } else {
                    for (index, word) in self.gpr[d..].iter().enumerate() {
                        memory
                            .write_u32(address.wrapping_add(index as u32 * 4), *word)
                            .map_err(mem_error)?;
                    }
                }
            }
            _ => return Err(unsupported()),
        }
        self.pc = next;
        Ok(())
    }

    fn carry(&mut self, value: bool) {
        self.xer = (self.xer & !XER_CA) | if value { XER_CA } else { 0 };
    }

    fn overflow(&mut self, value: bool) {
        self.xer = (self.xer & !XER_OV) | if value { XER_OV | XER_SO } else { 0 };
    }

    fn record(&mut self, value: u32) {
        self.compare(0, value, 0, true);
    }

    fn compare(&mut self, field: u32, left: u32, right: u32, signed: bool) {
        let order = if signed {
            (left as i32).cmp(&(right as i32))
        } else {
            left.cmp(&right)
        };
        let condition = match order {
            std::cmp::Ordering::Less => 8,
            std::cmp::Ordering::Greater => 4,
            std::cmp::Ordering::Equal => 2,
        };
        self.set_cr_field(field, condition | (self.xer >> 31));
    }

    fn set_cr_field(&mut self, field: u32, value: u32) {
        let shift = 28 - field * 4;
        self.cr = (self.cr & !(15 << shift)) | ((value & 15) << shift);
    }

    fn cr_bit(&self, bit: u32) -> bool {
        self.cr & (0x8000_0000 >> bit) != 0
    }

    fn set_cr_bit(&mut self, bit: u32, value: bool) {
        let mask = 0x8000_0000 >> bit;
        self.cr = (self.cr & !mask) | if value { mask } else { 0 };
    }

    fn branch_condition(&mut self, bo: u32, bi: u32, decrement: bool) -> bool {
        if decrement && bo & 4 == 0 {
            self.ctr = self.ctr.wrapping_sub(1);
        }
        let counter = !decrement || bo & 4 != 0 || ((self.ctr != 0) ^ (bo & 2 != 0));
        let condition = bo & 16 != 0 || self.cr_bit(bi) == (bo & 8 != 0);
        counter && condition
    }
}

fn add_with_carry(left: u32, right: u32, carry: bool) -> (u32, bool) {
    let result = left as u64 + right as u64 + u64::from(carry);
    (result as u32, result >> 32 != 0)
}

fn trap_condition(options: u32, left: u32, right: u32) -> bool {
    (options & 16 != 0 && (left as i32) < (right as i32))
        || (options & 8 != 0 && (left as i32) > (right as i32))
        || (options & 4 != 0 && left == right)
        || (options & 2 != 0 && left < right)
        || (options & 1 != 0 && left > right)
}

/// PowerPC numbers mask bits from MSB to LSB and allows MB > ME to wrap.
pub(crate) fn rotate_mask(begin: u32, end: u32) -> u32 {
    let left = u32::MAX >> begin;
    let right = u32::MAX << (31 - end);
    if begin <= end {
        left & right
    } else {
        left | right
    }
}
