//! Ricoh 5A22's 65C816 instruction set. Bus accesses and internal cycles
//! are separate: the SNES assigns each memory region a different speed.

use savestate::state;

pub(crate) const C: u8 = 0x01;
const Z: u8 = 0x02;
pub(crate) const I: u8 = 0x04;
const D: u8 = 0x08;
const X: u8 = 0x10;
const M: u8 = 0x20;
const V: u8 = 0x40;
const N: u8 = 0x80;

pub(crate) trait Bus {
    fn read(&mut self, addr: u32) -> u8;
    fn write(&mut self, addr: u32, value: u8);
    fn idle(&mut self);
    // SA-1 hardware interrupts take their vector directly from registers;
    // BRK/COP and the ordinary 5A22 still fetch both bytes from the bus.
    fn vector(&mut self, addr: u16, _hardware: bool) -> u16 {
        u16::from(self.read(u32::from(addr)))
            | u16::from(self.read(u32::from(addr.wrapping_add(1)))) << 8
    }
}

/// Registers as seen by the debugger. A includes the hidden B accumulator
/// when M=1; E is the emulation flag, separate from the status register.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    pub a: u16,
    pub x: u16,
    pub y: u16,
    pub s: u16,
    pub d: u16,
    pub pc: u16,
    pub dbr: u8,
    pub pbr: u8,
    pub p: u8,
    pub e: bool,
}

state!(Registers {
    a,
    x,
    y,
    s,
    d,
    pc,
    dbr,
    pbr,
    p,
    e
});

#[derive(Clone)]
pub(crate) struct Cpu {
    pub r: Registers,
    pub waiting: bool,
    pub stopped: bool,
}

state!(Cpu {
    r,
    waiting,
    stopped
});

#[derive(Clone, Copy)]
enum Mode {
    Direct,
    DirectX,
    DirectY,
    Absolute,
    AbsoluteX,
    AbsoluteY,
    Long,
    LongX,
    IndirectX,
    Indirect,
    IndirectY,
    IndirectLong,
    IndirectLongY,
    Stack,
    StackY,
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            r: Registers {
                a: 0,
                x: 0,
                y: 0,
                s: 0x1ff,
                d: 0,
                pc: 0,
                dbr: 0,
                pbr: 0,
                p: M | X | I,
                e: true,
            },
            waiting: false,
            stopped: false,
        }
    }

    fn m8(&self) -> bool {
        self.r.p & M != 0
    }
    fn x8(&self) -> bool {
        self.r.p & X != 0
    }

    pub fn valid_state(&self) -> bool {
        (!self.r.e || self.r.s & 0xff00 == 0x100 && self.r.p & (M | X) == M | X)
            && (!self.x8() || self.r.x < 256 && self.r.y < 256)
    }

    fn flag(&mut self, flag: u8, set: bool) {
        self.r.p = (self.r.p & !flag) | if set { flag } else { 0 };
    }

    fn nz(&mut self, value: u16, byte: bool) -> u16 {
        let value = value & if byte { 0xff } else { 0xffff };
        self.flag(Z, value == 0);
        self.flag(N, value & if byte { 0x80 } else { 0x8000 } != 0);
        value
    }

    fn set_a(&mut self, value: u16) {
        let v = self.nz(value, self.m8());
        self.r.a = if self.m8() { self.r.a & 0xff00 | v } else { v };
    }

    fn set_p(&mut self, value: u8) {
        self.r.p = value | if self.r.e { M | X } else { 0 };
        if self.x8() {
            self.r.x &= 0xff;
            self.r.y &= 0xff;
        }
    }

    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(u32::from(self.r.pbr) << 16 | u32::from(self.r.pc));
        self.r.pc = self.r.pc.wrapping_add(1);
        v
    }

    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus);
        u16::from(lo) | u16::from(self.fetch(bus)) << 8
    }

    fn immediate(&mut self, bus: &mut impl Bus, byte: bool) -> u16 {
        if byte {
            u16::from(self.fetch(bus))
        } else {
            self.fetch16(bus)
        }
    }

    fn read16(bus: &mut impl Bus, addr: u32) -> u16 {
        let lo = bus.read(addr & 0xffffff);
        u16::from(lo) | u16::from(bus.read(addr.wrapping_add(1) & 0xffffff)) << 8
    }

    fn read_value(bus: &mut impl Bus, addr: u32, byte: bool) -> u16 {
        if byte {
            u16::from(bus.read(addr & 0xffffff))
        } else {
            Self::read16(bus, addr)
        }
    }

    fn write_value(bus: &mut impl Bus, addr: u32, value: u16, byte: bool) {
        bus.write(addr & 0xffffff, value as u8);
        if !byte {
            bus.write(addr.wrapping_add(1) & 0xffffff, (value >> 8) as u8);
        }
    }

    /// Direct-page indexing wraps within its page in emulation mode,
    /// provided D's low byte is zero. Long-indirect pointers never wrap.
    fn direct(&self, offset: u16) -> u16 {
        if self.r.e && self.r.d & 0xff == 0 {
            self.r.d | (offset & 0xff)
        } else {
            self.r.d.wrapping_add(offset)
        }
    }

    fn pointer(&self, bus: &mut impl Bus, addr: u16, wrap: bool) -> u16 {
        let next = if wrap && self.r.e && self.r.d & 0xff == 0 {
            addr & 0xff00 | addr.wrapping_add(1) & 0xff
        } else {
            addr.wrapping_add(1)
        };
        u16::from(bus.read(u32::from(addr))) | u16::from(bus.read(u32::from(next))) << 8
    }

    fn address(&mut self, bus: &mut impl Bus, mode: Mode, write: bool) -> u32 {
        use Mode::*;
        let db = u32::from(self.r.dbr) << 16;
        match mode {
            Absolute => db | u32::from(self.fetch16(bus)),
            AbsoluteX | AbsoluteY => {
                let base = self.fetch16(bus);
                let index = if matches!(mode, AbsoluteX) {
                    self.r.x
                } else {
                    self.r.y
                };
                if write || !self.x8() || (base & 0xff) + index > 0xff {
                    bus.idle();
                }
                (db + u32::from(base) + u32::from(index)) & 0xffffff
            }
            Long | LongX => {
                let lo = self.fetch16(bus);
                let bank = self.fetch(bus);
                ((u32::from(bank) << 16 | u32::from(lo))
                    + if matches!(mode, LongX) {
                        u32::from(self.r.x)
                    } else {
                        0
                    })
                    & 0xffffff
            }
            Stack | StackY => {
                let offset = self.fetch(bus);
                bus.idle();
                let addr = self.r.s.wrapping_add(u16::from(offset));
                if matches!(mode, Stack) {
                    u32::from(addr)
                } else {
                    let base = self.pointer(bus, addr, false);
                    bus.idle();
                    (db + u32::from(base) + u32::from(self.r.y)) & 0xffffff
                }
            }
            _ => {
                let offset = self.fetch(bus);
                if self.r.d & 0xff != 0 {
                    bus.idle();
                }
                let mut addr = self.r.d.wrapping_add(u16::from(offset));
                match mode {
                    Direct => u32::from(addr),
                    DirectX | DirectY | IndirectX => {
                        bus.idle();
                        let index = if matches!(mode, DirectY) {
                            self.r.y
                        } else {
                            self.r.x
                        };
                        addr = self.direct(u16::from(offset).wrapping_add(index));
                        if matches!(mode, IndirectX) {
                            // Unlike (d) and (d),Y, the second pointer byte
                            // wraps in E mode even when D is unaligned.
                            let ptr = if self.r.e {
                                let lo = bus.read(u32::from(addr));
                                let hi = bus
                                    .read(u32::from(addr & 0xff00 | addr.wrapping_add(1) & 0xff));
                                u16::from(lo) | u16::from(hi) << 8
                            } else {
                                self.pointer(bus, addr, false)
                            };
                            db | u32::from(ptr)
                        } else {
                            u32::from(addr)
                        }
                    }
                    Indirect | IndirectY => {
                        let base = self.pointer(bus, addr, true);
                        if matches!(mode, IndirectY) {
                            if write || !self.x8() || (base & 0xff) + self.r.y > 0xff {
                                bus.idle();
                            }
                            (db + u32::from(base) + u32::from(self.r.y)) & 0xffffff
                        } else {
                            db | u32::from(base)
                        }
                    }
                    IndirectLong | IndirectLongY => {
                        let lo = self.pointer(bus, addr, false);
                        let bank = bus.read(u32::from(addr.wrapping_add(2)));
                        ((u32::from(bank) << 16 | u32::from(lo))
                            + if matches!(mode, IndirectLongY) {
                                u32::from(self.r.y)
                            } else {
                                0
                            })
                            & 0xffffff
                    }
                    _ => unreachable!(),
                }
            }
        }
    }

    fn push(&mut self, bus: &mut impl Bus, value: u8) {
        bus.write(u32::from(self.r.s), value);
        self.r.s = self.r.s.wrapping_sub(1);
        if self.r.e {
            self.r.s = 0x100 | self.r.s & 0xff;
        }
    }

    fn pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.r.s = self.r.s.wrapping_add(1);
        if self.r.e {
            self.r.s = 0x100 | self.r.s & 0xff;
        }
        bus.read(u32::from(self.r.s))
    }

    fn push16(&mut self, bus: &mut impl Bus, value: u16) {
        self.push(bus, (value >> 8) as u8);
        self.push(bus, value as u8);
    }

    fn pull16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.pull(bus);
        u16::from(lo) | u16::from(self.pull(bus)) << 8
    }

    /// Instructions added with the 816 use the full stack address during
    /// their operation, restoring the stack page afterwards when E=1.
    fn native_push(&mut self, bus: &mut impl Bus, value: u8) {
        bus.write(u32::from(self.r.s), value);
        self.r.s = self.r.s.wrapping_sub(1);
    }

    fn native_pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.r.s = self.r.s.wrapping_add(1);
        bus.read(u32::from(self.r.s))
    }

    fn stack_page(&mut self) {
        if self.r.e {
            self.r.s = 0x100 | self.r.s & 0xff;
        }
    }

    fn native_push16(&mut self, bus: &mut impl Bus, value: u16) {
        self.native_push(bus, (value >> 8) as u8);
        self.native_push(bus, value as u8);
        self.stack_page();
    }

    fn native_pull16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.native_pull(bus);
        let hi = self.native_pull(bus);
        self.stack_page();
        u16::from(lo) | u16::from(hi) << 8
    }

    fn compare(&mut self, lhs: u16, rhs: u16, byte: bool) {
        let mask = if byte { 0xff } else { 0xffff };
        self.flag(C, lhs & mask >= rhs);
        self.nz(lhs.wrapping_sub(rhs), byte);
    }

    /// Decimal arithmetic is digit-by-digit, including the 816's result
    /// for invalid BCD digits. V comes from the sum before the last adjust.
    fn adc(&mut self, value: u16, subtract: bool) {
        let mask: u32 = if self.m8() { 0xff } else { 0xffff };
        let sign = (mask + 1) >> 1;
        let lhs = u32::from(self.r.a) & mask;
        let rhs = u32::from(value) ^ if subtract { mask } else { 0 };
        let carry = u32::from(self.r.p & C != 0);
        let mut result = lhs + rhs + carry;
        if self.r.p & D != 0 {
            let mut c = carry;
            result = 0;
            for shift in (0..if self.m8() { 8 } else { 16 }).step_by(4) {
                let mut digit = ((lhs >> shift) & 15) + ((rhs >> shift) & 15) + c;
                if shift == if self.m8() { 4 } else { 12 } {
                    let partial = result | (digit << shift);
                    self.flag(V, (!(lhs ^ rhs) & (lhs ^ partial) & sign) != 0);
                }
                if !subtract && digit > 9 {
                    digit += 6;
                }
                c = u32::from(digit > 15);
                if subtract && digit <= 15 {
                    digit = digit.wrapping_sub(6);
                }
                result |= (digit & 15) << shift;
            }
            self.flag(C, c != 0);
        } else {
            self.flag(V, (!(lhs ^ rhs) & (lhs ^ result) & sign) != 0);
            self.flag(C, result > mask);
        }
        self.set_a(result as u16);
    }

    fn branch(&mut self, bus: &mut impl Bus, take: bool) {
        let offset = self.fetch(bus) as i8;
        if take {
            bus.idle();
            let target = self.r.pc.wrapping_add_signed(i16::from(offset));
            if self.r.e && self.r.pc & 0xff00 != target & 0xff00 {
                bus.idle();
            }
            self.r.pc = target;
        }
    }

    /// A hardware IRQ/NMI. The caller supplies the native-mode vector;
    /// emulation-mode vectors are 16 bytes further on.
    pub fn interrupt(&mut self, bus: &mut impl Bus, vector: u16) {
        self.waiting = false;
        bus.idle();
        bus.idle();
        self.exception(bus, vector, false);
    }

    fn exception(&mut self, bus: &mut impl Bus, vector: u16, software: bool) {
        if !self.r.e {
            self.push(bus, self.r.pbr);
        }
        self.push16(bus, self.r.pc);
        self.push(
            bus,
            if self.r.e && !software {
                self.r.p & !X
            } else {
                self.r.p
            },
        );
        self.r.p = self.r.p & !D | I;
        self.r.pbr = 0;
        self.r.pc = bus.vector(vector, !software);
    }

    pub fn step(&mut self, bus: &mut impl Bus) {
        use Mode::*;
        if self.waiting || self.stopped {
            bus.idle();
            return;
        }
        let op = self.fetch(bus);
        // ORA/AND/EOR/ADC/STA/LDA/CMP/SBC share fifteen addressing modes.
        let mode = match op & 0x1f {
            0x01 => Some(IndirectX),
            0x03 => Some(Stack),
            0x05 => Some(Direct),
            0x07 => Some(IndirectLong),
            0x0d => Some(Absolute),
            0x0f => Some(Long),
            0x11 => Some(IndirectY),
            0x12 => Some(Indirect),
            0x13 => Some(StackY),
            0x15 => Some(DirectX),
            0x17 => Some(IndirectLongY),
            0x19 => Some(AbsoluteY),
            0x1d => Some(AbsoluteX),
            0x1f => Some(LongX),
            _ => None,
        };
        if mode.is_some() || op & 0x1f == 9 && op != 0x89 {
            let group = op >> 5;
            let byte = self.m8();
            let addr = mode.map(|mode| self.address(bus, mode, group == 4));
            let value = if group == 4 {
                0
            } else if let Some(addr) = addr {
                Self::read_value(bus, addr, byte)
            } else {
                self.immediate(bus, byte)
            };
            match group {
                0 => self.set_a(self.r.a | value),
                1 => self.set_a(self.r.a & value),
                2 => self.set_a(self.r.a ^ value),
                3 => self.adc(value, false),
                4 => Self::write_value(bus, addr.unwrap(), self.r.a, byte),
                5 => self.set_a(value),
                6 => self.compare(self.r.a, value, byte),
                7 => self.adc(value, true),
                _ => unreachable!(),
            }
            return;
        }
        // Shifts, rotates, DEC and INC (accumulator and memory).
        if matches!(
            op,
            0x06 | 0x0a
                | 0x0e
                | 0x16
                | 0x1e
                | 0x26
                | 0x2a
                | 0x2e
                | 0x36
                | 0x3e
                | 0x46
                | 0x4a
                | 0x4e
                | 0x56
                | 0x5e
                | 0x66
                | 0x6a
                | 0x6e
                | 0x76
                | 0x7e
                | 0xc6
                | 0xce
                | 0xd6
                | 0xde
                | 0xe6
                | 0xee
                | 0xf6
                | 0xfe
                | 0x1a
                | 0x3a
        ) {
            let accumulator = op & 0xf == 0xa;
            let byte = self.m8();
            let addr = if accumulator {
                None
            } else {
                Some(self.address(
                    bus,
                    match op & 0x1f {
                        6 => Direct,
                        0xe => Absolute,
                        0x16 => DirectX,
                        _ => AbsoluteX,
                    },
                    true,
                ))
            };
            let value = addr.map_or(self.r.a, |a| Self::read_value(bus, a, byte));
            let top = if byte { 0x80 } else { 0x8000 };
            let carry = u16::from(self.r.p & C != 0);
            let result = match op {
                0x1a => value.wrapping_add(1),
                0x3a => value.wrapping_sub(1),
                _ => match op >> 5 {
                    0 => {
                        self.flag(C, value & top != 0);
                        value << 1
                    }
                    1 => {
                        self.flag(C, value & top != 0);
                        value << 1 | carry
                    }
                    2 => {
                        self.flag(C, value & 1 != 0);
                        (value & (top | (top - 1))) >> 1
                    }
                    3 => {
                        self.flag(C, value & 1 != 0);
                        ((value & (top | (top - 1))) >> 1) | (carry * top)
                    }
                    6 => value.wrapping_sub(1),
                    7 => value.wrapping_add(1),
                    _ => unreachable!(),
                },
            };
            bus.idle();
            if let Some(addr) = addr {
                self.nz(result, byte);
                // RMW writes the high byte first in 16-bit mode.
                if !byte {
                    bus.write((addr + 1) & 0xffffff, (result >> 8) as u8);
                }
                bus.write(addr & 0xffffff, result as u8);
            } else {
                self.set_a(result);
            }
            return;
        }
        match op {
            0x00 | 0x02 => {
                self.fetch(bus);
                let vector = match (op, self.r.e) {
                    (0, true) => 0xfffe,
                    (0, false) => 0xffe6,
                    (_, true) => 0xfff4,
                    (_, false) => 0xffe4,
                };
                self.exception(bus, vector, true);
            }
            0x04 | 0x0c | 0x14 | 0x1c => {
                let addr = self.address(bus, if op & 8 == 0 { Direct } else { Absolute }, true);
                let value = Self::read_value(bus, addr, self.m8());
                self.flag(Z, value & self.r.a == 0);
                let result = if op & 0x10 == 0 {
                    value | self.r.a
                } else {
                    value & !self.r.a
                };
                bus.idle();
                if !self.m8() {
                    bus.write((addr + 1) & 0xffffff, (result >> 8) as u8);
                }
                bus.write(addr, result as u8);
            }
            0x24 | 0x2c | 0x34 | 0x3c | 0x89 => {
                let byte = self.m8();
                let value = if op == 0x89 {
                    self.immediate(bus, byte)
                } else {
                    let addr = self.address(
                        bus,
                        match op {
                            0x24 => Direct,
                            0x2c => Absolute,
                            0x34 => DirectX,
                            _ => AbsoluteX,
                        },
                        false,
                    );
                    Self::read_value(bus, addr, byte)
                };
                self.flag(Z, (self.r.a & value) == 0);
                if op != 0x89 {
                    self.flag(N, value & if byte { 0x80 } else { 0x8000 } != 0);
                    self.flag(V, value & if byte { 0x40 } else { 0x4000 } != 0);
                }
            }
            0x10 => self.branch(bus, self.r.p & N == 0),
            0x30 => self.branch(bus, self.r.p & N != 0),
            0x50 => self.branch(bus, self.r.p & V == 0),
            0x70 => self.branch(bus, self.r.p & V != 0),
            0x90 => self.branch(bus, self.r.p & C == 0),
            0xb0 => self.branch(bus, self.r.p & C != 0),
            0xd0 => self.branch(bus, self.r.p & Z == 0),
            0xf0 => self.branch(bus, self.r.p & Z != 0),
            0x80 => self.branch(bus, true),
            0x82 => {
                let v = self.fetch16(bus);
                bus.idle();
                self.r.pc = self.r.pc.wrapping_add(v);
            }
            0x18 | 0x38 | 0x58 | 0x78 | 0xb8 | 0xd8 | 0xf8 => {
                bus.idle();
                let flag = match op {
                    0x18 | 0x38 => C,
                    0x58 | 0x78 => I,
                    0xb8 => V,
                    _ => D,
                };
                self.flag(flag, matches!(op, 0x38 | 0x78 | 0xf8));
            }
            0xc2 | 0xe2 => {
                let v = self.fetch(bus);
                bus.idle();
                self.set_p(if op == 0xc2 {
                    self.r.p & !v
                } else {
                    self.r.p | v
                });
            }
            0xfb => {
                bus.idle();
                let old = self.r.e;
                self.r.e = self.r.p & C != 0;
                self.flag(C, old);
                self.set_p(self.r.p);
                self.stack_page();
            }
            0x08 | 0x48 | 0x5a | 0xda | 0x8b | 0x4b | 0x0b => {
                bus.idle();
                let (v, byte) = match op {
                    0x08 => (u16::from(self.r.p), true),
                    0x48 => (self.r.a, self.m8()),
                    0x5a => (self.r.y, self.x8()),
                    0xda => (self.r.x, self.x8()),
                    0x8b => (u16::from(self.r.dbr), true),
                    0x4b => (u16::from(self.r.pbr), true),
                    _ => (self.r.d, false),
                };
                if op == 0x0b {
                    self.native_push16(bus, v);
                } else if byte {
                    self.push(bus, v as u8);
                } else {
                    self.push16(bus, v);
                }
            }
            0x28 | 0x68 | 0x7a | 0xfa | 0xab | 0x2b => {
                bus.idle();
                bus.idle();
                let byte = match op {
                    0x68 => self.m8(),
                    0x7a | 0xfa => self.x8(),
                    0x2b => false,
                    _ => true,
                };
                let v = if op == 0xab {
                    let v = self.native_pull(bus);
                    self.stack_page();
                    u16::from(v)
                } else if op == 0x2b {
                    self.native_pull16(bus)
                } else if byte {
                    u16::from(self.pull(bus))
                } else {
                    self.pull16(bus)
                };
                match op {
                    0x28 => self.set_p(v as u8),
                    0x68 => self.set_a(v),
                    0x7a => self.r.y = self.nz(v, byte),
                    0xfa => self.r.x = self.nz(v, byte),
                    0xab => self.r.dbr = self.nz(v, true) as u8,
                    _ => self.r.d = self.nz(v, false),
                }
            }
            0x62 | 0xd4 | 0xf4 => {
                let v = if op == 0xd4 {
                    let off = self.fetch(bus);
                    if self.r.d & 0xff != 0 {
                        bus.idle();
                    }
                    self.pointer(bus, self.r.d.wrapping_add(u16::from(off)), false)
                } else {
                    let v = self.fetch16(bus);
                    if op == 0x62 {
                        bus.idle();
                        self.r.pc.wrapping_add(v)
                    } else {
                        v
                    }
                };
                self.native_push16(bus, v);
            }
            0x20 => {
                let target = self.fetch16(bus);
                bus.idle();
                self.push16(bus, self.r.pc.wrapping_sub(1));
                self.r.pc = target;
            }
            0x22 => {
                let lo = self.fetch16(bus);
                self.native_push(bus, self.r.pbr);
                bus.idle();
                let bank = self.fetch(bus);
                let ret = self.r.pc.wrapping_sub(1);
                self.native_push16(bus, ret);
                self.r.pc = lo;
                self.r.pbr = bank;
            }
            0x4c => self.r.pc = self.fetch16(bus),
            0x5c => {
                let lo = self.fetch16(bus);
                self.r.pbr = self.fetch(bus);
                self.r.pc = lo;
            }
            0x6c | 0x7c | 0xdc | 0xfc => {
                let lo = self.fetch(bus);
                if op == 0xfc {
                    // This 816-only instruction does not wrap individual
                    // pushes in emulation mode, unlike the original JSR.
                    self.native_push16(bus, self.r.pc);
                }
                let hi = self.fetch(bus);
                let mut ptr = u16::from(lo) | u16::from(hi) << 8;
                let bank = if matches!(op, 0x7c | 0xfc) {
                    bus.idle();
                    ptr = ptr.wrapping_add(self.r.x);
                    u32::from(self.r.pbr) << 16
                } else {
                    0
                };
                let low = bus.read(bank | u32::from(ptr));
                let high = bus.read(bank | u32::from(ptr.wrapping_add(1)));
                self.r.pc = u16::from(low) | u16::from(high) << 8;
                if op == 0xdc {
                    self.r.pbr = bus.read(u32::from(ptr.wrapping_add(2)));
                }
            }
            0x60 | 0x6b | 0x40 => {
                bus.idle();
                bus.idle();
                if op == 0x40 {
                    let p = self.pull(bus);
                    self.set_p(p);
                    self.r.pc = self.pull16(bus);
                    if !self.r.e {
                        self.r.pbr = self.pull(bus);
                    }
                } else if op == 0x60 {
                    self.r.pc = self.pull16(bus).wrapping_add(1);
                    bus.idle();
                } else {
                    let lo = self.native_pull(bus);
                    let hi = self.native_pull(bus);
                    self.r.pbr = self.native_pull(bus);
                    self.stack_page();
                    self.r.pc = (u16::from(lo) | u16::from(hi) << 8).wrapping_add(1);
                }
            }
            0x44 | 0x54 => {
                let dest = self.fetch(bus);
                let source = self.fetch(bus);
                self.r.dbr = dest;
                let v = bus.read(u32::from(source) << 16 | u32::from(self.r.x));
                bus.write(u32::from(dest) << 16 | u32::from(self.r.y), v);
                bus.idle();
                bus.idle();
                let delta = if op == 0x54 { 1 } else { 0xffff };
                let mask = if self.x8() { 0xff } else { 0xffff };
                self.r.x = self.r.x.wrapping_add(delta) & mask;
                self.r.y = self.r.y.wrapping_add(delta) & mask;
                self.r.a = self.r.a.wrapping_sub(1);
                if self.r.a != 0xffff {
                    self.r.pc = self.r.pc.wrapping_sub(3);
                }
            }
            0xa0 | 0xa2 | 0xa4 | 0xa6 | 0xac | 0xae | 0xb4 | 0xb6 | 0xbc | 0xbe | 0xc0 | 0xc4
            | 0xcc | 0xe0 | 0xe4 | 0xec => {
                let byte = self.x8();
                let v = if op & 0xf == 0 || op == 0xa2 {
                    self.immediate(bus, byte)
                } else {
                    let mode = match op {
                        0xa4 | 0xa6 | 0xc4 | 0xe4 => Direct,
                        0xb4 => DirectX,
                        0xb6 => DirectY,
                        0xbc => AbsoluteX,
                        0xbe => AbsoluteY,
                        _ => Absolute,
                    };
                    let addr = self.address(bus, mode, false);
                    Self::read_value(bus, addr, byte)
                };
                match op >> 5 {
                    5 => {
                        let v = self.nz(v, byte);
                        if op & 2 == 0 {
                            self.r.y = v;
                        } else {
                            self.r.x = v;
                        }
                    }
                    6 => self.compare(self.r.y, v, byte),
                    _ => self.compare(self.r.x, v, byte),
                }
            }
            0x64 | 0x74 | 0x84 | 0x86 | 0x8c | 0x8e | 0x94 | 0x96 | 0x9c | 0x9e => {
                let mode = match op {
                    0x64 | 0x84 | 0x86 => Direct,
                    0x74 | 0x94 => DirectX,
                    0x96 => DirectY,
                    0x9e => AbsoluteX,
                    _ => Absolute,
                };
                let addr = self.address(bus, mode, true);
                let zero = matches!(op, 0x64 | 0x74 | 0x9c | 0x9e);
                let v = if zero {
                    0
                } else if op & 2 == 0 {
                    self.r.y
                } else {
                    self.r.x
                };
                Self::write_value(bus, addr, v, if zero { self.m8() } else { self.x8() });
            }
            0x88 | 0xc8 | 0xca | 0xe8 => {
                bus.idle();
                let x = matches!(op, 0xca | 0xe8);
                let v = if x { self.r.x } else { self.r.y };
                let v = self.nz(
                    v.wrapping_add(if matches!(op, 0xc8 | 0xe8) { 1 } else { 0xffff }),
                    self.x8(),
                );
                if x {
                    self.r.x = v;
                } else {
                    self.r.y = v;
                }
            }
            0x8a | 0x98 | 0xa8 | 0xaa | 0x9a | 0xba | 0x9b | 0xbb | 0x1b | 0x3b | 0x5b | 0x7b => {
                bus.idle();
                match op {
                    0x8a => self.set_a(self.r.x),
                    0x98 => self.set_a(self.r.y),
                    0xa8 => self.r.y = self.nz(self.r.a, self.x8()),
                    0xaa => self.r.x = self.nz(self.r.a, self.x8()),
                    0x9a => {
                        self.r.s = self.r.x;
                        self.stack_page();
                    }
                    0xba => self.r.x = self.nz(self.r.s, self.x8()),
                    0x9b => self.r.y = self.nz(self.r.x, self.x8()),
                    0xbb => self.r.x = self.nz(self.r.y, self.x8()),
                    0x1b => {
                        self.r.s = self.r.a;
                        self.stack_page();
                    }
                    0x3b => self.r.a = self.nz(self.r.s, false),
                    0x5b => self.r.d = self.nz(self.r.a, false),
                    0x7b => self.r.a = self.nz(self.r.d, false),
                    _ => unreachable!(),
                }
            }
            0xeb => {
                bus.idle();
                bus.idle();
                self.r.a = self.r.a.rotate_left(8);
                self.nz(self.r.a, true);
            }
            0xcb | 0xdb => {
                bus.idle();
                bus.idle();
                if op == 0xcb {
                    self.waiting = true;
                } else {
                    self.stopped = true;
                }
            }
            0x42 => {
                self.fetch(bus);
            }
            0xea => bus.idle(),
            _ => unreachable!("all 256 opcodes decoded: {op:02x}"),
        }
    }
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
