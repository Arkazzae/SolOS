//! The integer part of Allegrex. Each step executes one instruction, including
//! a branch's delay slot on the following step. This is functional emulation;
//! caches, privileged state and cycle timing are not implemented yet.
//!
//! Encoding cross-checks (the implementation below is independent):
//! - <https://github.com/hrydgard/ppsspp/blob/master/Core/MIPS/MIPSTables.cpp>
//! - <https://github.com/hrydgard/ppsspp/blob/master/Core/MIPS/Interpreter.cpp>
//! - <https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/cpu_alu/cpu_div.expected>
//!
//! Signed arithmetic overflow is reported as a host error using the MIPS
//! instruction definition. Precise PSP exception delivery and hardware
//! verification of these three trapping arithmetic forms remain future work.
//!
//! PSP hardware's LL bit is set by LL and survives ordinary guest stores and
//! SC; SC does not compare addresses. Exceptions/context switches clear it.
//! Memory's global write generation additionally detects external HLE/GE/host
//! writes, conservatively cancelling even unrelated writes. Guest instruction
//! writes refresh a valid generation, preserving observed Allegrex behaviour.
//! Host context switches must call clear_reservation. Hardware vectors:
//! https://github.com/hrydgard/pspautotests/blob/master/tests/cpu/lsu/llsc.expected

use crate::fpu::{Fpu, FpuError};
use crate::memory::{Memory, MemoryError, RAM_BASE, RAM_SIZE};
use crate::vfpu::{Vfpu, VfpuError};
use std::fmt;
use std::mem::offset_of;

/// Where compiled code (the JIT) finds the delay-slot flag: a byte, 0 or 1.
pub const DELAY_SLOT_OFFSET: usize = offset_of!(Cpu, in_delay_slot);

/// Keep aligned RAM fetches in the decoder. The full word reader handles aliasing, scratchpad,
/// VRAM and error reporting, but a normal instruction fetch needs just one range/alignment test.
#[inline(always)]
fn read_word(memory: &Memory, address: u32) -> Result<u32, MemoryError> {
    let offset = address.wrapping_sub(RAM_BASE);
    // Rotation moves the two alignment bits above every valid RAM word index.
    if offset.rotate_right(2) < RAM_SIZE as u32 / 4 {
        let start = offset as usize;
        let bytes = &memory.plain_bytes(true)[start..start + 4];
        Ok(u32::from_le_bytes(bytes.try_into().unwrap()))
    } else {
        memory.read_u32(address)
    }
}

#[test]
fn word_fetch_matches_the_bus_at_ram_boundaries_and_mirrors() {
    let mut memory = Memory::new();
    let last = RAM_BASE + RAM_SIZE as u32 - 4;
    memory.write_u32(RAM_BASE, 0x1234_5678).unwrap();
    memory.write_u32(last, 0x90ab_cdef).unwrap();
    for base in [
        RAM_BASE - 4,
        RAM_BASE,
        last,
        last + 4,
        0x0001_0000,
        0x0400_0000,
    ] {
        for mirror in [0, 0x4000_0000, 0x8000_0000, 0xc000_0000] {
            for byte in 0..4 {
                let address = base + mirror + byte;
                assert_eq!(read_word(&memory, address), memory.read_u32(address));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepOutcome {
    Executed,
    /// The host handles this call. PC already points to the next instruction.
    Syscall {
        code: u32,
    },
    /// A debugger stop, with PC already advanced.
    Break {
        code: u32,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CpuError {
    Memory(MemoryError),
    Kernel {
        pc: u32,
        message: String,
    },
    FloatingPoint {
        pc: u32,
        error: FpuError,
    },
    Vector {
        pc: u32,
        error: VfpuError,
    },
    /// The machine host intercepted an import that has no HLE implementation.
    UnresolvedImport {
        pc: u32,
        library: String,
        nid: u32,
    },
    ReservedInstruction {
        pc: u32,
        instruction: u32,
    },
    ArithmeticOverflow {
        pc: u32,
    },
    /// Nested control transfers have hardware-specific behavior that this
    /// first interpreter deliberately does not attempt to emulate.
    BranchInDelaySlot {
        pc: u32,
    },
}

impl From<MemoryError> for CpuError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}

impl fmt::Display for CpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "{error}"),
            Self::Kernel { pc, message } => write!(f, "{message}; kernel boundary at {pc:#010x}"),
            Self::FloatingPoint { pc, error } => write!(f, "{error} at {pc:#010x}"),
            Self::Vector { pc, error } => write!(f, "{error} at {pc:#010x}"),
            Self::UnresolvedImport { pc, library, nid } => write!(
                f,
                "unresolved PSP import {library} NID {nid:#010x} at {pc:#010x}"
            ),
            Self::ReservedInstruction { pc, instruction } => {
                write!(
                    f,
                    "unsupported instruction {instruction:#010x} at {pc:#010x}"
                )
            }
            Self::ArithmeticOverflow { pc } => write!(f, "integer overflow at {pc:#010x}"),
            Self::BranchInDelaySlot { pc } => write!(f, "branch in delay slot at {pc:#010x}"),
        }
    }
}

impl std::error::Error for CpuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory(error) => Some(error),
            Self::FloatingPoint { error, .. } => Some(error),
            Self::Vector { error, .. } => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Cpu {
    pub r: [u32; 32],
    pub fpu: Fpu,
    pub vfpu: Vfpu,
    pub hi: u32,
    pub lo: u32,
    /// Use `jump` when repositioning execution so pending branches are cleared.
    pub pc: u32,
    /// The instruction after the current one (a pending branch's destination
    /// while executing its delay slot).
    pub next_pc: u32,
    in_delay_slot: bool,
    reservation: Option<u64>,
}

impl Cpu {
    pub fn new(entry: u32) -> Self {
        Self {
            r: [0; 32],
            fpu: Fpu::default(),
            vfpu: Vfpu::default(),
            hi: 0,
            lo: 0,
            pc: entry,
            next_pc: entry.wrapping_add(4),
            in_delay_slot: false,
            reservation: None,
        }
    }

    pub fn in_delay_slot(&self) -> bool {
        self.in_delay_slot
    }

    /// Repositions the debugger/program counter and discards a pending branch.
    pub fn jump(&mut self, address: u32) {
        self.clear_reservation();
        self.pc = address;
        self.next_pc = address.wrapping_add(4);
        self.in_delay_slot = false;
    }

    /// Exception entry, host control transfers and context switches abandon an
    /// outstanding atomic read/modify/write sequence.
    pub fn clear_reservation(&mut self) {
        self.reservation = None;
    }

    /// External writes invalidate a reservation between instruction batches.
    pub fn reservation_stale(&self, generation: u64) -> bool {
        self.reservation.is_some_and(|pending| pending != generation)
    }

    /// A pending reservation follows guest stores to their final generation.
    pub fn refresh_reservation(&mut self, generation: u64) {
        if self.reservation.is_some() {
            self.reservation = Some(generation);
        }
    }

    fn write_reg(&mut self, index: usize, value: u32) {
        if index != 0 {
            self.r[index] = value;
        }
    }

    fn set_hilo(&mut self, value: u64) {
        self.hi = (value >> 32) as u32;
        self.lo = value as u32;
    }

    /// Errors leave PC at the failing instruction and do not commit its
    /// destination. SYSCALL/BREAK are successful steps reported to the host.
    #[inline(always)]
    pub fn step(&mut self, memory: &mut Memory) -> Result<StepOutcome, CpuError> {
        self.begin_batch(memory);
        let result = self.step_instruction(memory);
        self.end_batch(memory, result.is_err());
        result
    }

    /// Only guest instructions can write memory until `end_batch`. The kernel,
    /// GE and host all run outside this interval.
    pub(crate) fn begin_batch(&mut self, memory: &Memory) {
        // A debugger can write the register file between batches.
        self.r[0] = 0;
        if self.reservation_stale(memory.write_generation()) {
            self.clear_reservation();
        }
    }

    pub(crate) fn end_batch(&mut self, memory: &Memory, fault: bool) {
        if fault {
            self.clear_reservation();
        } else {
            self.refresh_reservation(memory.write_generation());
        }
    }

    #[inline(always)]
    pub(crate) fn step_instruction(&mut self, memory: &mut Memory) -> Result<StepOutcome, CpuError> {
        let instruction = read_word(memory, self.pc)?;
        let opcode = instruction >> 26;
        let rs = ((instruction >> 21) & 31) as usize;
        let rt = ((instruction >> 16) & 31) as usize;
        let rd = ((instruction >> 11) & 31) as usize;
        let shift = (instruction >> 6) & 31;
        let function = instruction & 63;
        let a = self.r[rs];
        let b = self.r[rt];
        let immediate = instruction as u16;
        let signed_immediate = i32::from(immediate as i16) as u32;
        let address = a.wrapping_add(signed_immediate);
        // A delay slot is illegal only for a control transfer. Check in
        // those decoder arms before updating link registers, without
        // decoding the entire branch set a second time for every slot.
        let check_branch = || {
            if self.in_delay_slot {
                Err(CpuError::BranchInDelaySlot { pc: self.pc })
            } else {
                Ok(())
            }
        };
        let reserved = || CpuError::ReservedInstruction {
            pc: self.pc,
            instruction,
        };
        let overflow = || CpuError::ArithmeticOverflow { pc: self.pc };

        let mut outcome = StepOutcome::Executed;
        // (taken, likely, target). Untaken ordinary branches still have a
        // delay slot, while an untaken likely branch annuls that instruction.
        let mut branch: Option<(bool, bool, u32)> = None;
        let pc = self.pc;
        let branch_target = || pc.wrapping_add(4).wrapping_add(signed_immediate << 2);

        match opcode {
            0 => match function {
                0x00 => self.write_reg(rd, b << shift),
                0x02 => self.write_reg(
                    rd,
                    if rs & 1 != 0 {
                        b.rotate_right(shift)
                    } else {
                        b >> shift
                    },
                ),
                0x03 => self.write_reg(rd, ((b as i32) >> shift) as u32),
                0x04 => self.write_reg(rd, b << (a & 31)),
                0x06 => self.write_reg(
                    rd,
                    if shift & 1 != 0 {
                        b.rotate_right(a)
                    } else {
                        b >> (a & 31)
                    },
                ),
                0x07 => self.write_reg(rd, ((b as i32) >> (a & 31)) as u32),
                0x08 | 0x09 => {
                    check_branch()?;
                    // Allegrex ignores low address bits on register jumps.
                    branch = Some((true, false, a & !3));
                    if function == 0x09 {
                        self.write_reg(rd, self.pc.wrapping_add(8));
                    }
                }
                0x0a => {
                    if b == 0 {
                        self.write_reg(rd, a);
                    }
                }
                0x0b => {
                    if b != 0 {
                        self.write_reg(rd, a);
                    }
                }
                0x0c => {
                    self.clear_reservation();
                    outcome = StepOutcome::Syscall {
                        code: (instruction >> 6) & 0x000f_ffff,
                    }
                }
                0x0d => {
                    self.clear_reservation();
                    outcome = StepOutcome::Break {
                        code: (instruction >> 6) & 0x000f_ffff,
                    }
                }
                0x0f => {} // SYNC: memory accesses are synchronous in this core.
                0x10 => self.write_reg(rd, self.hi),
                0x11 => self.hi = a,
                0x12 => self.write_reg(rd, self.lo),
                0x13 => self.lo = a,
                0x16 => self.write_reg(rd, a.leading_zeros()),
                0x17 => self.write_reg(rd, a.leading_ones()),
                0x18 | 0x19 | 0x1c | 0x1d | 0x2e | 0x2f => {
                    let product = if function & 1 == 0 {
                        (i64::from(a as i32) * i64::from(b as i32)) as u64
                    } else {
                        u64::from(a) * u64::from(b)
                    };
                    let previous = (u64::from(self.hi) << 32) | u64::from(self.lo);
                    self.set_hilo(match function {
                        0x1c | 0x1d => previous.wrapping_add(product),
                        0x2e | 0x2f => previous.wrapping_sub(product),
                        _ => product,
                    });
                }
                0x1a => {
                    let (dividend, divisor) = (a as i32, b as i32);
                    (self.lo, self.hi) = if divisor == 0 {
                        (if dividend < 0 { 1 } else { u32::MAX }, a)
                    } else if dividend == i32::MIN && divisor == -1 {
                        (i32::MIN as u32, 0)
                    } else {
                        ((dividend / divisor) as u32, (dividend % divisor) as u32)
                    };
                }
                0x1b => {
                    (self.lo, self.hi) = match a.checked_div(b) {
                        Some(quotient) => (quotient, a % b),
                        // Allegrex's unsigned divider returns 16 one bits for
                        // a dividend that fits in 16 bits, otherwise 32.
                        None => (if a <= 0xffff { 0xffff } else { u32::MAX }, a),
                    };
                }
                0x20 => self.write_reg(
                    rd,
                    (a as i32).checked_add(b as i32).ok_or_else(overflow)? as u32,
                ),
                0x21 => self.write_reg(rd, a.wrapping_add(b)),
                0x22 => self.write_reg(
                    rd,
                    (a as i32).checked_sub(b as i32).ok_or_else(overflow)? as u32,
                ),
                0x23 => self.write_reg(rd, a.wrapping_sub(b)),
                0x24 => self.write_reg(rd, a & b),
                0x25 => self.write_reg(rd, a | b),
                0x26 => self.write_reg(rd, a ^ b),
                0x27 => self.write_reg(rd, !(a | b)),
                0x2a => self.write_reg(rd, u32::from((a as i32) < (b as i32))),
                0x2b => self.write_reg(rd, u32::from(a < b)),
                0x2c => self.write_reg(rd, (a as i32).max(b as i32) as u32),
                0x2d => self.write_reg(rd, (a as i32).min(b as i32) as u32),
                _ => return Err(reserved()),
            },
            1 if matches!(rt, 0..=3 | 16..=19) => {
                check_branch()?;
                let taken = if rt & 1 == 0 {
                    (a as i32) < 0
                } else {
                    (a as i32) >= 0
                };
                if rt & 16 != 0 {
                    self.write_reg(31, self.pc.wrapping_add(8));
                }
                branch = Some((taken, rt & 2 != 0, branch_target()));
            }
            2 | 3 => {
                check_branch()?;
                let target =
                    (self.pc.wrapping_add(4) & 0xf000_0000) | ((instruction & 0x03ff_ffff) << 2);
                branch = Some((true, false, target));
                if opcode == 3 {
                    self.write_reg(31, self.pc.wrapping_add(8));
                }
            }
            4..=7 | 20..=23 => {
                check_branch()?;
                let taken = match opcode & 3 {
                    0 => a == b,
                    1 => a != b,
                    2 => (a as i32) <= 0,
                    _ => (a as i32) > 0,
                };
                branch = Some((taken, opcode >= 20, branch_target()));
            }
            8 => self.write_reg(
                rt,
                (a as i32)
                    .checked_add(signed_immediate as i32)
                    .ok_or_else(overflow)? as u32,
            ),
            9 => self.write_reg(rt, a.wrapping_add(signed_immediate)),
            10 => self.write_reg(rt, u32::from((a as i32) < (signed_immediate as i32))),
            11 => self.write_reg(rt, u32::from(a < signed_immediate)),
            12 => self.write_reg(rt, a & u32::from(immediate)),
            13 => self.write_reg(rt, a | u32::from(immediate)),
            14 => self.write_reg(rt, a ^ u32::from(immediate)),
            15 => self.write_reg(rt, u32::from(immediate) << 16),
            17 => {
                let fpu_error = |error| CpuError::FloatingPoint { pc: self.pc, error };
                match rs {
                    0 => self.write_reg(rt, self.fpu.r[rd]),
                    2 => {
                        let value = self.fpu.read_control(rd as u8).map_err(fpu_error)?;
                        self.write_reg(rt, value);
                    }
                    4 => self.fpu.r[rd] = b,
                    6 => self.fpu.write_control(rd as u8, b).map_err(fpu_error)?,
                    8 if rt <= 3 => {
                        check_branch()?;
                        let taken = self.fpu.condition() == (rt & 1 != 0);
                        branch = Some((taken, rt & 2 != 0, branch_target()));
                    }
                    16 | 20 => self.fpu.execute(instruction).map_err(fpu_error)?,
                    _ => return Err(reserved()),
                }
            }
            18 => {
                let vector_error = |error| CpuError::Vector { pc: self.pc, error };
                let encoded = (instruction & 255) as u8;
                match rs {
                    3 => {
                        // MFV/MFVC. The documented interlock uses $zero and
                        // selector 255; it does not access a register.
                        if rt != 0 {
                            let value = if encoded < 128 {
                                self.vfpu.read_scalar(encoded)
                            } else {
                                self.vfpu.read_control(encoded - 128)
                            }
                            .map_err(vector_error)?;
                            self.write_reg(rt, value);
                        }
                    }
                    7 => {
                        if encoded < 128 {
                            self.vfpu.write_scalar(encoded, b)
                        } else {
                            self.vfpu.write_control(encoded - 128, b)
                        }
                        .map_err(vector_error)?;
                    }
                    8 => {
                        check_branch()?;
                        if rt >> 2 >= 6 {
                            return Err(reserved());
                        }
                        let condition = self.vfpu.condition((rt >> 2) as u8);
                        branch = Some((condition == (rt & 1 != 0), rt & 2 != 0, branch_target()));
                    }
                    _ => return Err(reserved()),
                }
            }
            24 | 25 | 27 | 52 | 55 | 60 | 63 => {
                self.vfpu
                    .execute(instruction)
                    .map_err(|error| CpuError::Vector { pc: self.pc, error })?;
            }
            31 => match function {
                0 if shift + (rd as u32) < 32 => {
                    // EXT: rd encodes size - 1.
                    let mask = u32::MAX >> (31 - rd as u32);
                    self.write_reg(rt, (a >> shift) & mask);
                }
                4 if rd as u32 >= shift => {
                    // INS: rd encodes the top bit.
                    let mask = (u32::MAX >> (31 - (rd as u32 - shift))) << shift;
                    self.write_reg(rt, (b & !mask) | ((a << shift) & mask));
                }
                0x18 => {} // Allegrex encodes this SPECIAL3 space as NOP.
                0x20 => {
                    let value = match shift {
                        0..=15 if shift & 1 == 0 => {
                            ((b & 0x00ff_00ff) << 8) | ((b & 0xff00_ff00) >> 8)
                        }
                        0..=15 => b.swap_bytes(),
                        16..=19 => (b as u8 as i8 as i32) as u32,
                        24..=27 => (b as u16 as i16 as i32) as u32,
                        _ => b.reverse_bits(),
                    };
                    self.write_reg(rd, value);
                }
                _ => return Err(reserved()),
            },
            32 => self.write_reg(rt, (memory.read_u8(address)? as i8 as i32) as u32),
            33 => self.write_reg(rt, (memory.read_u16(address)? as i16 as i32) as u32),
            34 | 38 => {
                let word = read_word(memory, address & !3)?;
                let shift = if opcode == 34 {
                    (3 - (address & 3)) * 8
                } else {
                    (address & 3) * 8
                };
                let (mask, value) = if opcode == 34 {
                    (u32::MAX << shift, word << shift)
                } else {
                    (u32::MAX >> shift, word >> shift)
                };
                self.write_reg(rt, (b & !mask) | value);
            }
            35 => self.write_reg(rt, read_word(memory, address)?),
            36 => self.write_reg(rt, u32::from(memory.read_u8(address)?)),
            37 => self.write_reg(rt, u32::from(memory.read_u16(address)?)),
            40 => memory.write_u8(address, b as u8)?,
            41 => memory.write_u16(address, b as u16)?,
            42 | 46 => {
                let aligned = address & !3;
                let word = memory.read_u32(aligned)?;
                let shift = if opcode == 42 {
                    (3 - (address & 3)) * 8
                } else {
                    (address & 3) * 8
                };
                let (mask, value) = if opcode == 42 {
                    (u32::MAX >> shift, b >> shift)
                } else {
                    (u32::MAX << shift, b << shift)
                };
                memory.write_u32(aligned, (word & !mask) | value)?;
            }
            43 => memory.write_u32(address, b)?,
            47 => self.clear_reservation(), // CACHE: coherent memory; conservatively abandon LL/SC.
            48 => {
                let value = memory.read_u32(address)?;
                self.reservation = Some(memory.write_generation());
                self.write_reg(rt, value);
            }
            56 => {
                if address & 3 != 0 {
                    return Err(MemoryError::Unaligned {
                        address,
                        alignment: 4,
                    }
                    .into());
                }
                memory.check_range(address, 4)?;
                // Guest stores preserve Allegrex's LL bit. External writes
                // were checked at the start of this batch.
                let success = self.reservation.is_some();
                if success {
                    memory.write_u32(address, b)?;
                }
                self.write_reg(rt, u32::from(success));
            }
            49 => self.fpu.r[rt] = read_word(memory, address)?,
            50 | 58 => {
                let vector_address = a.wrapping_add(i32::from((immediate & 0xfffc) as i16) as u32);
                let encoded = rt as u8 | ((instruction as u8 & 3) << 5);
                if opcode == 50 {
                    let value = read_word(memory, vector_address)?;
                    self.vfpu.write_scalar(encoded, value)
                } else {
                    let value = self
                        .vfpu
                        .read_scalar(encoded)
                        .map_err(|error| CpuError::Vector { pc: self.pc, error })?;
                    memory.write_u32(vector_address, value)?;
                    Ok(())
                }
                .map_err(|error| CpuError::Vector { pc: self.pc, error })?;
            }
            53 | 54 | 61 | 62 => {
                let vector_address = a.wrapping_add(i32::from((immediate & 0xfffc) as i16) as u32);
                let alignment = if matches!(opcode, 54 | 62) { 16 } else { 4 };
                if vector_address & (u32::from(alignment) - 1) != 0 {
                    return Err(MemoryError::Unaligned {
                        address: vector_address,
                        alignment,
                    }
                    .into());
                }
                let encoded = rt as u8 | ((instruction as u8 & 1) << 5);
                let offset = ((vector_address >> 2) & 3) as usize;
                let (start, first, count) = if matches!(opcode, 54 | 62) {
                    (vector_address, 0, 4)
                } else if instruction & 2 != 0 {
                    (vector_address, 0, 4 - offset)
                } else {
                    (vector_address & !15, 3 - offset, offset + 1)
                };
                // Validate the entire transfer before committing any lane or
                // memory word, including at the end of a mapped region.
                memory.check_range(start, count * 4)?;
                // A full load overwrites all four lanes. Partial loads retain only the other lanes.
                let mut values = if matches!(opcode, 53 | 54) && count == 4 {
                    [0; 4]
                } else {
                    self.vfpu
                        .read_vector(encoded, 4)
                        .map_err(|error| CpuError::Vector { pc: self.pc, error })?
                };
                if matches!(opcode, 53 | 54) {
                    for lane in 0..count {
                        values[first + lane] = read_word(memory, start + lane as u32 * 4)?;
                    }
                    self.vfpu
                        .write_vector(encoded, 4, values)
                        .map_err(|error| CpuError::Vector { pc: self.pc, error })?;
                } else {
                    for lane in 0..count {
                        memory.write_u32(start + lane as u32 * 4, values[first + lane])?;
                    }
                }
            }
            57 => memory.write_u32(address, self.fpu.r[rt])?,
            _ => return Err(reserved()),
        }

        if let Some((taken, likely, target)) = branch {
            if !taken && likely {
                self.pc = self.pc.wrapping_add(8);
                self.next_pc = self.pc.wrapping_add(4);
                self.in_delay_slot = false;
            } else {
                self.pc = self.next_pc;
                self.next_pc = if taken {
                    target
                } else {
                    self.next_pc.wrapping_add(4)
                };
                self.in_delay_slot = true;
            }
        } else {
            self.pc = self.next_pc;
            self.next_pc = self.next_pc.wrapping_add(4);
            self.in_delay_slot = false;
        }
        Ok(outcome)
    }
}
