//! The ARM7DI that runs the AICA's sound driver: the ARM instruction set of the version 4 architecture (no
//! Thumb), seven modes with their banked registers, the exceptions, and the FIQ and IRQ lines.
//!
//! The core owns the registers; memory is a [`ArmBus`]. Between instructions `r[15]` is the address of the
//! next one; while one runs it reads as that address plus 8, as the chip's pipeline shows it (plus 12 when a
//! register-specified shift reads it). Timing is approximate: an instruction costs the cycles of its kind.

pub const N: u32 = 1 << 31;
pub const Z: u32 = 1 << 30;
pub const C: u32 = 1 << 29;
pub const V: u32 = 1 << 28;
pub const I: u32 = 1 << 7;
pub const F: u32 = 1 << 6;
pub const T: u32 = 1 << 5;

pub const USER: u32 = 0x10;
pub const FIQ: u32 = 0x11;
pub const IRQ: u32 = 0x12;
pub const SVC: u32 = 0x13;
pub const ABORT: u32 = 0x17;
pub const UNDEFINED: u32 = 0x1B;
pub const SYSTEM: u32 = 0x1F;

pub trait ArmBus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, value: u8);
    fn write16(&mut self, addr: u32, value: u16);
    fn write32(&mut self, addr: u32, value: u32);
}

/// Which bank of r13 and r14 a mode has: user and system share the first.
fn bank(mode: u32) -> usize {
    match mode {
        FIQ => 1,
        IRQ => 2,
        SVC => 3,
        ABORT => 4,
        UNDEFINED => 5,
        _ => 0,
    }
}

#[derive(Clone, Debug)]
pub struct Arm7 {
    pub r: [u32; 16],
    pub cpsr: u32,
    /// The saved PSRs of FIQ, IRQ, supervisor, abort and undefined modes.
    spsr: [u32; 5],
    /// r13 and r14 of each bank, the current mode's being in `r`.
    banked: [[u32; 2]; 6],
    /// r8-r12 of FIQ mode and of the other modes: the set that is not in `r`.
    fiq_high: [u32; 5],
    other_high: [u32; 5],
    pub fiq_line: bool,
    pub irq_line: bool,
    jumped: bool,
}

impl Default for Arm7 {
    fn default() -> Self {
        let mut cpu = Arm7 {
            r: [0; 16],
            cpsr: 0,
            spsr: [0; 5],
            banked: [[0; 2]; 6],
            fiq_high: [0; 5],
            other_high: [0; 5],
            fiq_line: false,
            irq_line: false,
            jumped: false,
        };
        cpu.reset();
        cpu
    }
}

fn add_flags(a: u32, b: u32, carry: u32) -> (u32, u32) {
    let wide = a as u64 + b as u64 + carry as u64;
    let result = wide as u32;
    let c = if wide >> 32 != 0 { C } else { 0 };
    let v = if (!(a ^ b) & (a ^ result)) >> 31 != 0 { V } else { 0 };
    (result, c | v)
}

fn sub_flags(a: u32, b: u32, carry: u32) -> (u32, u32) {
    // a - b - (1 - carry) is a + !b + carry.
    let (result, flags) = add_flags(a, !b, carry);
    (result, flags)
}

impl Arm7 {
    pub fn new() -> Arm7 {
        Arm7::default()
    }

    /// The reset state: supervisor mode, interrupts off, running from 0.
    pub fn reset(&mut self) {
        self.r = [0; 16];
        self.banked = [[0; 2]; 6];
        self.spsr = [0; 5];
        self.fiq_high = [0; 5];
        self.other_high = [0; 5];
        self.cpsr = SVC | I | F;
        self.jumped = false;
    }

    pub fn mode(&self) -> u32 {
        self.cpsr & 0x1F
    }

    /// Changes the mode bits of CPSR, swapping the banked registers.
    fn set_mode(&mut self, new: u32) {
        let old = self.mode();
        if old == new {
            return;
        }
        let (ob, nb) = (bank(old), bank(new));
        if ob != nb {
            self.banked[ob] = [self.r[13], self.r[14]];
            self.r[13] = self.banked[nb][0];
            self.r[14] = self.banked[nb][1];
        }
        if (old == FIQ) != (new == FIQ) {
            let (saved, loaded) = if old == FIQ { (&mut self.fiq_high, &self.other_high) } else { (&mut self.other_high, &self.fiq_high) };
            saved.copy_from_slice(&self.r[8..13]);
            self.r[8..13].copy_from_slice(loaded);
        }
        self.cpsr = (self.cpsr & !0x1F) | new;
    }

    fn spsr_index(&self) -> Option<usize> {
        match self.mode() {
            FIQ => Some(0),
            IRQ => Some(1),
            SVC => Some(2),
            ABORT => Some(3),
            UNDEFINED => Some(4),
            _ => None,
        }
    }

    fn spsr(&self) -> u32 {
        self.spsr_index().map_or(self.cpsr, |i| self.spsr[i])
    }

    /// Writes CPSR whole (the mode may change).
    fn set_cpsr(&mut self, value: u32) {
        self.set_mode(value & 0x1F);
        self.cpsr = (self.cpsr & 0x1F) | (value & !0x1F);
    }

    /// Returns from an exception: CPSR takes the saved PSR of the mode it leaves.
    fn restore_cpsr(&mut self) {
        if let Some(i) = self.spsr_index() {
            let saved = self.spsr[i];
            self.set_cpsr(saved);
        }
    }

    fn exception(&mut self, mode: u32, vector: u32, link: u32) {
        let old = self.cpsr;
        self.set_mode(mode);
        if let Some(i) = self.spsr_index() {
            self.spsr[i] = old;
        }
        self.r[14] = link;
        self.cpsr = (self.cpsr | I) & !T;
        if mode == FIQ {
            self.cpsr |= F;
        }
        self.r[15] = vector;
    }

    fn condition(&self, cond: u32) -> bool {
        let (n, z, c, v) = (self.cpsr & N != 0, self.cpsr & Z != 0, self.cpsr & C != 0, self.cpsr & V != 0);
        match cond {
            0 => z,
            1 => !z,
            2 => c,
            3 => !c,
            4 => n,
            5 => !n,
            6 => v,
            7 => !v,
            8 => c && !z,
            9 => !c || z,
            10 => n == v,
            11 => n != v,
            12 => !z && n == v,
            13 => z || n != v,
            14 => true,
            _ => false,
        }
    }

    fn set_nz(&mut self, result: u32) {
        self.cpsr = (self.cpsr & !(N | Z)) | (result & N) | if result == 0 { Z } else { 0 };
    }

    fn write_pc(&mut self, value: u32) {
        self.r[15] = value & !3;
        self.jumped = true;
    }

    /// Runs one instruction, or takes a pending interrupt; returns the cycles it took.
    pub fn step<B: ArmBus>(&mut self, bus: &mut B) -> u32 {
        if self.fiq_line && self.cpsr & F == 0 {
            let link = self.r[15].wrapping_add(4);
            self.exception(FIQ, 0x1C, link);
            return 3;
        }
        if self.irq_line && self.cpsr & I == 0 {
            let link = self.r[15].wrapping_add(4);
            self.exception(IRQ, 0x18, link);
            return 3;
        }
        let pc = self.r[15];
        let op = bus.read32(pc & !3);
        self.r[15] = pc.wrapping_add(8);
        self.jumped = false;
        let cycles = if self.condition(op >> 28) { self.execute(bus, op, pc) } else { 1 };
        if !self.jumped {
            self.r[15] = pc.wrapping_add(4);
        }
        cycles
    }

    fn execute<B: ArmBus>(&mut self, bus: &mut B, op: u32, pc: u32) -> u32 {
        match (op >> 25) & 7 {
            class @ (0 | 1) => {
                if op & 0x0FFF_FFF0 == 0x012F_FF10 {
                    // BX: no Thumb here, so the target is taken as an ARM address.
                    let target = self.r[(op & 15) as usize];
                    self.write_pc(target);
                    3
                } else if class == 0 && op & 0x0FC0_00F0 == 0x0000_0090 {
                    self.multiply(op)
                } else if class == 0 && op & 0x0F80_00F0 == 0x0080_0090 {
                    self.multiply_long(op)
                } else if class == 0 && op & 0x0FB0_0FF0 == 0x0100_0090 {
                    self.swap(bus, op)
                } else if class == 0 && op & 0x0E00_0090 == 0x0000_0090 && op & 0x60 != 0 {
                    self.halfword(bus, op, pc)
                } else if (op >> 23) & 3 == 2 && op & (1 << 20) == 0 {
                    // TST, TEQ, CMP and CMN without S are the PSR transfers.
                    self.psr_transfer(op)
                } else {
                    self.data_processing(op)
                }
            }
            2 => self.single_transfer(bus, op, pc, true),
            3 => {
                if op & 0x10 != 0 {
                    // The undefined instruction space.
                    self.exception(UNDEFINED, 0x04, pc.wrapping_add(4));
                    self.jumped = true;
                    3
                } else {
                    self.single_transfer(bus, op, pc, false)
                }
            }
            4 => self.block_transfer(bus, op),
            5 => {
                let offset = (((op << 8) as i32) >> 6) as u32;
                if op & (1 << 24) != 0 {
                    self.r[14] = pc.wrapping_add(4);
                }
                self.write_pc(pc.wrapping_add(8).wrapping_add(offset));
                3
            }
            6 | 7 => {
                if op & (1 << 24) != 0 && (op >> 25) & 7 == 7 {
                    // SWI
                    self.exception(SVC, 0x08, pc.wrapping_add(4));
                } else {
                    // Coprocessors: there are none.
                    self.exception(UNDEFINED, 0x04, pc.wrapping_add(4));
                }
                self.jumped = true;
                3
            }
            _ => unreachable!(),
        }
    }

    /// The shifter operand of a data-processing or load/store instruction: (value, carry out).
    fn shifted(&mut self, op: u32, by_register: bool) -> (u32, bool) {
        let rm = (op & 15) as usize;
        let mut value = self.r[rm];
        if by_register && rm == 15 {
            value = value.wrapping_add(4);
        }
        let carry_in = self.cpsr & C != 0;
        let kind = (op >> 5) & 3;
        let amount = if by_register { self.r[((op >> 8) & 15) as usize] & 0xFF } else { (op >> 7) & 31 };
        if by_register && amount == 0 {
            return (value, carry_in);
        }
        match kind {
            0 => match amount {
                0 => (value, carry_in),
                1..=31 => (value << amount, value >> (32 - amount) & 1 != 0),
                32 => (0, value & 1 != 0),
                _ => (0, false),
            },
            1 => match (amount, by_register) {
                (0, false) | (32, _) => (0, value >> 31 != 0),
                (1..=31, _) => (value >> amount, value >> (amount - 1) & 1 != 0),
                _ => (0, false),
            },
            2 => match (amount, by_register) {
                (1..=31, _) => (((value as i32) >> amount) as u32, value >> (amount - 1) & 1 != 0),
                _ => (((value as i32) >> 31) as u32, value >> 31 != 0),
            },
            _ => {
                if amount == 0 && !by_register {
                    // RRX
                    ((value >> 1) | (carry_in as u32) << 31, value & 1 != 0)
                } else {
                    let n = amount & 31;
                    if n == 0 { (value, value >> 31 != 0) } else { (value.rotate_right(n), value >> (n - 1) & 1 != 0) }
                }
            }
        }
    }

    fn data_processing(&mut self, op: u32) -> u32 {
        let opcode = (op >> 21) & 15;
        let s = op & (1 << 20) != 0;
        let rn = ((op >> 16) & 15) as usize;
        let rd = ((op >> 12) & 15) as usize;
        let by_register = op & (1 << 25) == 0 && op & 0x10 != 0;
        let (b, shifter_carry) = if op & (1 << 25) != 0 {
            let rot = ((op >> 8) & 15) * 2;
            let v = (op & 0xFF).rotate_right(rot);
            (v, if rot == 0 { self.cpsr & C != 0 } else { v >> 31 != 0 })
        } else {
            self.shifted(op, by_register)
        };
        let mut a = self.r[rn];
        if by_register && rn == 15 {
            a = a.wrapping_add(4);
        }
        let carry = (self.cpsr & C != 0) as u32;
        let logical_carry = if shifter_carry { C } else { 0 };
        // (result, flags to set when S: C and V bits for arithmetic, C for logical), and whether Rd is written.
        let (result, arith, write): (u32, Option<u32>, bool) = match opcode {
            0 | 8 => (a & b, None, opcode == 0),
            1 | 9 => (a ^ b, None, opcode == 1),
            2 | 10 => {
                let (r, f) = sub_flags(a, b, 1);
                (r, Some(f), opcode == 2)
            }
            3 => {
                let (r, f) = sub_flags(b, a, 1);
                (r, Some(f), true)
            }
            4 | 11 => {
                let (r, f) = add_flags(a, b, 0);
                (r, Some(f), opcode == 4)
            }
            5 => {
                let (r, f) = add_flags(a, b, carry);
                (r, Some(f), true)
            }
            6 => {
                let (r, f) = sub_flags(a, b, carry);
                (r, Some(f), true)
            }
            7 => {
                let (r, f) = sub_flags(b, a, carry);
                (r, Some(f), true)
            }
            12 => (a | b, None, true),
            13 => (b, None, true),
            14 => (a & !b, None, true),
            _ => (!b, None, true),
        };
        if s {
            if rd == 15 && write {
                // Writing the PC with S set returns from the exception.
                self.restore_cpsr();
            } else {
                self.set_nz(result);
                self.cpsr = match arith {
                    Some(f) => (self.cpsr & !(C | V)) | f,
                    None => (self.cpsr & !C) | logical_carry,
                };
            }
        }
        if write {
            if rd == 15 {
                self.write_pc(result);
                return 3;
            }
            self.r[rd] = result;
        }
        1 + by_register as u32
    }

    /// MRS and MSR.
    fn psr_transfer(&mut self, op: u32) -> u32 {
        let spsr = op & (1 << 22) != 0;
        if op & 0x01BF_0FFF == 0x010F_0000 {
            let rd = ((op >> 12) & 15) as usize;
            self.r[rd] = if spsr { self.spsr() } else { self.cpsr };
            return 1;
        }
        if op & 0x01B0_F000 == 0x0120_F000 {
            let value = if op & (1 << 25) != 0 { (op & 0xFF).rotate_right(((op >> 8) & 15) * 2) } else { self.r[(op & 15) as usize] };
            let mut mask = 0u32;
            if op & (1 << 19) != 0 {
                mask |= 0xFF00_0000;
            }
            if op & (1 << 16) != 0 && (spsr || self.mode() != USER) {
                mask |= 0x0000_00FF;
            }
            if spsr {
                if let Some(i) = self.spsr_index() {
                    self.spsr[i] = (self.spsr[i] & !mask) | (value & mask);
                }
            } else {
                let new = (self.cpsr & !mask) | (value & mask);
                self.set_cpsr(new);
            }
            return 1;
        }
        // Another shape: not a transfer the chip defines; treat it as a plain data operation.
        self.data_processing(op)
    }

    fn multiply(&mut self, op: u32) -> u32 {
        let (rd, rn, rs, rm) = (((op >> 16) & 15) as usize, ((op >> 12) & 15) as usize, ((op >> 8) & 15) as usize, (op & 15) as usize);
        let mut result = self.r[rm].wrapping_mul(self.r[rs]);
        if op & (1 << 21) != 0 {
            result = result.wrapping_add(self.r[rn]);
        }
        if op & (1 << 20) != 0 {
            self.set_nz(result);
        }
        self.r[rd] = result;
        3
    }

    fn multiply_long(&mut self, op: u32) -> u32 {
        let (hi, lo, rs, rm) = (((op >> 16) & 15) as usize, ((op >> 12) & 15) as usize, ((op >> 8) & 15) as usize, (op & 15) as usize);
        let signed = op & (1 << 22) != 0;
        let mut product = if signed {
            (self.r[rm] as i32 as i64 * self.r[rs] as i32 as i64) as u64
        } else {
            self.r[rm] as u64 * self.r[rs] as u64
        };
        if op & (1 << 21) != 0 {
            product = product.wrapping_add((self.r[hi] as u64) << 32 | self.r[lo] as u64);
        }
        if op & (1 << 20) != 0 {
            self.cpsr = (self.cpsr & !(N | Z)) | if product >> 63 != 0 { N } else { 0 } | if product == 0 { Z } else { 0 };
        }
        self.r[lo] = product as u32;
        self.r[hi] = (product >> 32) as u32;
        4
    }

    fn swap<B: ArmBus>(&mut self, bus: &mut B, op: u32) -> u32 {
        let (rn, rd, rm) = (((op >> 16) & 15) as usize, ((op >> 12) & 15) as usize, (op & 15) as usize);
        let addr = self.r[rn];
        let value = self.r[rm];
        if op & (1 << 22) != 0 {
            let old = bus.read8(addr) as u32;
            bus.write8(addr, value as u8);
            self.r[rd] = old;
        } else {
            let old = bus.read32(addr & !3).rotate_right(8 * (addr & 3));
            bus.write32(addr & !3, value);
            self.r[rd] = old;
        }
        4
    }

    /// LDRH, STRH, LDRSB and LDRSH.
    fn halfword<B: ArmBus>(&mut self, bus: &mut B, op: u32, pc: u32) -> u32 {
        let (pre, up, imm, wb, load) = (op & (1 << 24) != 0, op & (1 << 23) != 0, op & (1 << 22) != 0, op & (1 << 21) != 0, op & (1 << 20) != 0);
        let (rn, rd) = (((op >> 16) & 15) as usize, ((op >> 12) & 15) as usize);
        let offset = if imm { (op >> 4 & 0xF0) | (op & 0xF) } else { self.r[(op & 15) as usize] };
        let base = self.r[rn];
        let moved = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let addr = if pre { moved } else { base };
        let sh = (op >> 5) & 3;
        if load {
            let value = match sh {
                1 => (bus.read16(addr & !1) as u32).rotate_right(8 * (addr & 1)),
                2 => bus.read8(addr) as i8 as u32,
                _ => {
                    if addr & 1 != 0 { bus.read8(addr) as i8 as u32 } else { bus.read16(addr) as i16 as u32 }
                }
            };
            if (!pre || wb) && rn != rd {
                self.r[rn] = moved;
            }
            if rd == 15 {
                self.write_pc(value);
            } else {
                self.r[rd] = value;
            }
            3
        } else {
            let value = if rd == 15 { pc.wrapping_add(12) } else { self.r[rd] };
            bus.write16(addr & !1, value as u16);
            if !pre || wb {
                self.r[rn] = moved;
            }
            2
        }
    }

    fn single_transfer<B: ArmBus>(&mut self, bus: &mut B, op: u32, pc: u32, immediate: bool) -> u32 {
        let (pre, up, byte, wb, load) = (op & (1 << 24) != 0, op & (1 << 23) != 0, op & (1 << 22) != 0, op & (1 << 21) != 0, op & (1 << 20) != 0);
        let (rn, rd) = (((op >> 16) & 15) as usize, ((op >> 12) & 15) as usize);
        let offset = if immediate { op & 0xFFF } else { self.shifted(op & !0x10, false).0 };
        let base = self.r[rn];
        let moved = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let addr = if pre { moved } else { base };
        let writeback = !pre || wb;
        if load {
            let value = if byte { bus.read8(addr) as u32 } else { bus.read32(addr & !3).rotate_right(8 * (addr & 3)) };
            if writeback && rn != rd {
                self.r[rn] = moved;
            }
            if rd == 15 {
                self.write_pc(value);
                return 5;
            }
            self.r[rd] = value;
            3
        } else {
            let value = if rd == 15 { pc.wrapping_add(12) } else { self.r[rd] };
            if byte {
                bus.write8(addr, value as u8);
            } else {
                bus.write32(addr & !3, value);
            }
            if writeback {
                self.r[rn] = moved;
            }
            2
        }
    }

    fn block_transfer<B: ArmBus>(&mut self, bus: &mut B, op: u32) -> u32 {
        let (pre, up, s, wb, load) = (op & (1 << 24) != 0, op & (1 << 23) != 0, op & (1 << 22) != 0, op & (1 << 21) != 0, op & (1 << 20) != 0);
        let rn = ((op >> 16) & 15) as usize;
        let list = op & 0xFFFF;
        let count = list.count_ones();
        let base = self.r[rn];
        let (start, end) = match (pre, up) {
            (false, true) => (base, base.wrapping_add(4 * count)),
            (true, true) => (base.wrapping_add(4), base.wrapping_add(4 * count)),
            (false, false) => (base.wrapping_sub(4 * count).wrapping_add(4), base.wrapping_sub(4 * count)),
            (true, false) => (base.wrapping_sub(4 * count), base.wrapping_sub(4 * count)),
        };
        // S without r15 in a load, or in a store, reaches the user registers.
        let user_bank = s && !(load && list & 0x8000 != 0);
        let saved_mode = self.mode();
        if user_bank && saved_mode != USER && saved_mode != SYSTEM {
            self.set_mode(USER);
        }
        let mut addr = start & !3;
        let mut first = true;
        for reg in 0..16usize {
            if list >> reg & 1 == 0 {
                continue;
            }
            if load {
                let value = bus.read32(addr);
                if reg == 15 {
                    self.write_pc(value);
                    if s {
                        // Restore after the mode is back below.
                    }
                } else {
                    self.r[reg] = value;
                }
            } else {
                let value = if reg == 15 {
                    self.r[15].wrapping_add(4)
                } else if reg == rn && !first && wb {
                    end
                } else {
                    self.r[reg]
                };
                bus.write32(addr, value);
            }
            first = false;
            addr = addr.wrapping_add(4);
        }
        if user_bank && saved_mode != USER && saved_mode != SYSTEM {
            self.set_mode(saved_mode);
        }
        if wb && !(load && list >> rn & 1 != 0) {
            self.r[rn] = end;
        }
        if load && s && list & 0x8000 != 0 {
            self.restore_cpsr();
        }
        if load && list & 0x8000 != 0 { 2 + count + 2 } else if load { 2 + count } else { 1 + count }
    }
}

savestate::state!(Arm7 { r, cpsr, spsr, banked, fiq_high, other_high, fiq_line, irq_line, jumped });
