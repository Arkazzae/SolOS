//! NVC (V810 family). Timings are nominal instruction costs. There is no
//! prefetch/cache or bus contention model.

use super::VirtualBoy;
use savestate::state;

const Z: u32 = 1;
const S: u32 = 2;
const OV: u32 = 4;
const CY: u32 = 8;
const ID: u32 = 1 << 12;
const AE: u32 = 1 << 13;
const EP: u32 = 1 << 14;
const NP: u32 = 1 << 15;
const PSW: usize = 5;
const STATUS_MASK: u32 = 0xff3ff;

#[derive(Clone)]
pub(super) struct Cpu {
    pub(super) r: [u32; 32],
    pub(super) pc: u32,
    sys: [u32; 32],
    pub(super) halted: bool,
    fatal: u16,
}

state!(Cpu {
    r,
    pc,
    sys,
    halted,
    fatal
});

fn signed(value: u32, bits: u32) -> u32 {
    ((value << (32 - bits)) as i32 >> (32 - bits)) as u32
}

impl Cpu {
    pub fn new() -> Self {
        let mut sys = [0; 32];
        sys[4] = 0xfff0;
        sys[PSW] = NP;
        sys[6] = 0x5346;
        sys[7] = 0xe0;
        Self {
            r: [0; 32],
            pc: 0xfffffff0,
            sys,
            halted: false,
            fatal: 0,
        }
    }

    pub fn valid(&self) -> bool {
        self.r[0] == 0
            && self.pc & 1 == 0
            && self.sys[6] == 0x5346
            && self.sys[7] == 0xe0
            && (self.fatal == 0 || self.halted)
            && [0, 2, 25].iter().all(|&i| self.sys[i] & 1 == 0)
            && [1, 3, PSW].iter().all(|&i| self.sys[i] & !STATUS_MASK == 0)
    }

    pub fn fault(&self) -> Option<String> {
        (self.fatal != 0)
            .then(|| format!("V810 fatal exception {:04x} at {:08x}", self.fatal, self.pc))
    }

    fn set_sys(&mut self, n: usize, value: u32) {
        self.sys[n] = match n {
            0 | 2 | 25 => value & !1,
            1 | 3 | PSW => value & STATUS_MASK,
            24 => value & 2,
            29 => value,
            31 => (value as i32).unsigned_abs(),
            _ => return,
        };
    }

    fn exception(&mut self, code: u16, restore: u32) {
        let psw = self.sys[PSW];
        if psw & NP != 0 {
            self.halted = true;
            self.fatal = code;
            self.pc = restore;
            return;
        }
        let code = u32::from(code);
        if psw & EP != 0 {
            self.sys[2] = restore;
            self.sys[3] = psw;
            self.sys[4] = (self.sys[4] & 0xffff) | (code << 16);
            self.sys[PSW] |= NP;
            self.pc = 0xffffffd0;
        } else {
            self.sys[0] = restore;
            self.sys[1] = psw;
            self.sys[4] = (self.sys[4] & 0xffff0000) | code;
            self.sys[PSW] |= EP;
            self.pc = 0xffff0000
                | match code {
                    0xff60..=0xff70 => 0xff60,
                    _ => code & !15,
                };
        }
        self.sys[PSW] = (self.sys[PSW] & !AE) | ID;
    }

    pub fn interrupt(&mut self, level: u32) {
        let psw = self.sys[PSW];
        if psw & (NP | EP | ID) == 0 && level >= psw >> 16 && self.fatal == 0 {
            self.halted = false;
            self.exception(0xfe00 + (level << 4) as u16, self.pc);
            self.sys[PSW] = (self.sys[PSW] & 0xffff) | ((level + 1) << 16);
        }
    }

    fn condition(&self, cond: u32) -> bool {
        let psw = self.sys[PSW];
        let sign = psw & S != 0;
        let zero = psw & Z != 0;
        let overflow = psw & OV != 0;
        let carry = psw & CY != 0;
        let yes = match cond & 7 {
            0 => overflow,
            1 => carry,
            2 => zero,
            3 => zero || carry,
            4 => sign,
            5 => true,
            6 => sign != overflow,
            _ => sign != overflow || zero,
        };
        yes ^ (cond & 8 != 0)
    }

    fn flags(&mut self, v: u32, overflow: bool) -> u32 {
        self.sys[PSW] = (self.sys[PSW] & !(Z | S | OV))
            | u32::from(v == 0)
            | ((v >> 30) & S)
            | (u32::from(overflow) << 2);
        v
    }

    fn carry(&mut self, carry: bool) {
        self.sys[PSW] = (self.sys[PSW] & !CY) | (u32::from(carry) << 3);
    }

    fn add(&mut self, a: u32, b: u32) -> u32 {
        let (v, carry) = a.overflowing_add(b);
        self.carry(carry);
        self.flags(v, ((a ^ v) & (b ^ v)) >> 31 != 0)
    }

    fn sub(&mut self, a: u32, b: u32) -> u32 {
        let (v, borrow) = a.overflowing_sub(b);
        self.carry(borrow);
        self.flags(v, ((a ^ v) & (a ^ b)) >> 31 != 0)
    }

    fn shift(&mut self, op: u32, v: u32, bits: u32) -> u32 {
        self.carry(
            bits != 0
                && if op == 4 {
                    v & (1 << (32 - bits)) != 0
                } else {
                    v & (1 << (bits - 1)) != 0
                },
        );
        let value = match op {
            4 => v << bits,
            5 => v >> bits,
            _ => ((v as i32) >> bits) as u32,
        };
        self.flags(value, false)
    }

    fn multiply(&mut self, a: u32, b: u32, unsigned: bool) -> u32 {
        let (product, overflow) = if unsigned {
            let p = u64::from(a) * u64::from(b);
            (p, p > u64::from(u32::MAX))
        } else {
            let p = i64::from(a as i32) * i64::from(b as i32);
            (p as u64, p != i64::from(p as i32))
        };
        self.r[30] = (product >> 32) as u32;
        self.flags(product as u32, overflow)
    }

    fn divide(&mut self, a: u32, b: u32, unsigned: bool) -> u32 {
        if unsigned {
            self.r[30] = a % b;
            self.flags(a / b, false)
        } else {
            let (q, overflow) = (a as i32).overflowing_div(b as i32);
            self.r[30] = (a as i32).wrapping_rem(b as i32) as u32;
            self.flags(q as u32, overflow)
        }
    }

    fn float_error(&mut self, flag: u32, code: u16, pc: u32) {
        self.sys[PSW] |= flag;
        self.exception(code, pc);
    }

    // Reject undefined operands before doing host floating-point arithmetic.
    fn float(&mut self, op: u32, src: u32, dest: usize, pc: u32) {
        let x = f32::from_bits(src);
        let y = f32::from_bits(self.r[dest]);
        let invalid = |v: f32| !v.is_finite() || v.is_subnormal();
        if (op != 2 && invalid(x)) || (matches!(op, 0 | 4..=7) && invalid(y)) {
            return self.float_error(0x200, 0xff60, pc);
        }
        if op == 0 {
            self.carry(y < x);
            self.flags(
                if y == x {
                    0
                } else if y < x {
                    u32::MAX
                } else {
                    1
                },
                false,
            );
            return;
        }
        if matches!(op, 3 | 11) {
            let n = if op == 3 {
                x.round_ties_even()
            } else {
                x.trunc()
            };
            if !(-2147483648.0..2147483648.0).contains(&n) {
                return self.float_error(0x100, 0xff70, pc);
            }
            if n != x {
                self.sys[PSW] |= 0x10;
            }
            self.r[dest] = self.flags(n as i32 as u32, false);
            return;
        }
        if op == 7 && x == 0.0 {
            return if y == 0.0 {
                self.float_error(0x100, 0xff70, pc)
            } else {
                self.float_error(0x80, 0xff68, pc)
            };
        }
        let (x, y) = (f64::from(x), f64::from(y));
        let result = match op {
            2 => f64::from(src as i32),
            4 => y + x,
            5 => y - x,
            6 => y * x,
            _ => y / x,
        };
        let mut v = result as f32;
        if !v.is_finite() {
            return self.float_error(0x40, 0xff64, pc);
        }
        if v.is_subnormal() || (v == 0.0 && result != 0.0) {
            self.sys[PSW] |= 0x20;
            v = 0.0;
        } else if f64::from(v) != result {
            self.sys[PSW] |= 0x10;
        }
        self.carry(v.is_sign_negative());
        self.flags(v.to_bits(), false);
        if v == 0.0 {
            self.sys[PSW] |= Z;
        }
        self.r[dest] = v.to_bits();
    }

    fn extended(&mut self, op: u32, a: u32, dest: usize, pc: u32) -> u32 {
        let b = self.r[dest];
        match op {
            0 | 2..=7 | 11 => {
                self.float(op, a, dest, pc);
                if op == 7 { 44 } else { 12 }
            }
            8 => {
                self.r[dest] = (b & 0xffff0000) | u32::from((b as u16).swap_bytes());
                6
            }
            9 => {
                self.r[dest] = b.rotate_left(16);
                1
            }
            10 => {
                self.r[dest] = a.reverse_bits();
                22
            }
            12 => {
                self.r[dest] = b.wrapping_mul(signed(a, 17));
                9
            }
            _ => {
                self.exception(0xff90, pc);
                8
            }
        }
    }
}

impl VirtualBoy {
    /// Advance exactly one instruction, or one word for a bit-string opcode.
    pub(super) fn step(&mut self) -> u32 {
        let pc = self.cpu.pc;
        if self.cpu.sys[PSW] & AE != 0 && self.cpu.sys[25] == pc {
            self.cpu.exception(0xffc0, pc);
            return 8;
        }
        let ins = u32::from(self.read16(pc));
        let op = ins >> 10;
        let src = ins & 31;
        let dst = ((ins >> 5) & 31) as usize;
        let a = self.cpu.r[src as usize];
        let b = self.cpu.r[dst];
        let imm = if op >= 0x28 {
            u32::from(self.read16(pc.wrapping_add(2)))
        } else {
            0
        };
        let addr = a.wrapping_add(signed(imm, 16));
        let cpu = &mut self.cpu;
        cpu.pc = pc.wrapping_add(if op >= 0x28 { 4 } else { 2 });
        let mut cycles = 1;
        match op {
            0 => cpu.r[dst] = a,
            1 => cpu.r[dst] = cpu.add(b, a),
            2 => cpu.r[dst] = cpu.sub(b, a),
            3 => {
                cpu.sub(b, a);
            }
            4 | 5 | 7 | 0x14 | 0x15 | 0x17 => {
                let bits = if op < 16 { a & 31 } else { src };
                cpu.r[dst] = cpu.shift(op & 15, b, bits);
            }
            6 => {
                cpu.pc = a & !1;
                cycles = 3;
            }
            8 | 10 => {
                cpu.r[dst] = cpu.multiply(b, a, op == 10);
                cycles = 13;
            }
            9 | 11 => {
                if a == 0 {
                    cpu.exception(0xff80, pc);
                } else {
                    cpu.r[dst] = cpu.divide(b, a, op == 11);
                }
                cycles = if op == 9 { 38 } else { 36 };
            }
            12 => cpu.r[dst] = cpu.flags(b | a, false),
            13 => cpu.r[dst] = cpu.flags(b & a, false),
            14 => cpu.r[dst] = cpu.flags(b ^ a, false),
            15 => cpu.r[dst] = cpu.flags(!a, false),
            0x10 => cpu.r[dst] = signed(src, 5),
            0x11 => cpu.r[dst] = cpu.add(b, signed(src, 5)),
            0x12 => cpu.r[dst] = u32::from(cpu.condition(src)),
            0x13 => {
                cpu.sub(b, signed(src, 5));
            }
            0x16 => {
                cpu.sys[PSW] &= !ID;
                cycles = 12;
            }
            0x18 => {
                cpu.exception(0xffa0 + src as u16, cpu.pc);
                cycles = 15;
            }
            0x19 => {
                let n = if cpu.sys[PSW] & NP != 0 { 2 } else { 0 };
                cpu.pc = cpu.sys[n];
                cpu.sys[PSW] = cpu.sys[n + 1];
                cycles = 10;
            }
            0x1a => cpu.halted = true,
            0x1c => cpu.set_sys(src as usize, b),
            0x1d => cpu.r[dst] = cpu.sys[src as usize],
            0x1e => {
                cpu.sys[PSW] |= ID;
                cycles = 12;
            }
            0x1f => {
                self.bit_string(src, pc);
                cycles = 12;
            }
            0x20..=0x27 => {
                if cpu.condition(ins >> 9) {
                    cpu.pc = pc.wrapping_add(signed(ins, 9)) & !1;
                    cycles = 3;
                }
            }
            0x28 => cpu.r[dst] = addr,
            0x29 => cpu.r[dst] = cpu.add(a, signed(imm, 16)),
            0x2a | 0x2b => {
                if op == 0x2b {
                    cpu.r[31] = cpu.pc;
                }
                cpu.pc = pc.wrapping_add(signed((ins << 16) | imm, 26)) & !1;
                cycles = 3;
            }
            0x2c => cpu.r[dst] = cpu.flags(a | imm, false),
            0x2d => cpu.r[dst] = cpu.flags(a & imm, false),
            0x2e => cpu.r[dst] = cpu.flags(a ^ imm, false),
            0x2f => cpu.r[dst] = a.wrapping_add(imm << 16),
            0x30 | 0x31 | 0x33 | 0x38 | 0x39 | 0x3b => {
                self.cpu.r[dst] = match op {
                    0x30 => self.read8(addr) as i8 as u32,
                    0x31 => self.read16(addr) as i16 as u32,
                    0x38 => u32::from(self.read8(addr)),
                    0x39 => u32::from(self.read16(addr)),
                    _ => self.read32(addr),
                };
                cycles = if op & 3 == 3 { 5 } else { 3 };
            }
            0x34 | 0x35 | 0x37 | 0x3c | 0x3d | 0x3f => {
                match op & 3 {
                    0 => self.write8(addr, b),
                    1 => self.write16(addr, b as u16),
                    _ => self.write32(addr, b),
                }
                cycles = if op & 3 == 3 { 4 } else { 2 };
            }
            0x3a => {
                let v = self.read32(addr);
                self.cpu.sub(b, v);
                self.write32(addr, if b == v { self.cpu.r[30] } else { v });
                self.cpu.r[dst] = v;
                cycles = 26;
            }
            0x3e => cycles = cpu.extended(imm >> 10, a, dst, pc),
            _ => {
                cpu.exception(0xff90, pc);
                cycles = 8;
            }
        }
        self.cpu.r[0] = 0;
        cycles
    }

    fn bit_string(&mut self, op: u32, pc: u32) {
        if !matches!(op, 0..=3 | 8..=15) {
            return self.cpu.exception(0xff90, pc);
        }
        let r = &mut self.cpu.r;
        r[30] &= !3;
        r[27] &= 31;
        let (src, offset, len) = (r[30], r[27], r[28]);
        if op < 4 {
            self.cpu.sys[PSW] |= Z;
            let word = self.read32(src);
            let r = &mut self.cpu.r;
            for _ in 0..len.min(32) {
                let bit = word >> r[27] & 1;
                r[28] -= 1;
                r[27] = r[27].wrapping_add(if op & 1 == 0 { 1 } else { u32::MAX }) & 31;
                let end = r[27] == if op & 1 == 0 { 0 } else { 31 };
                if end {
                    r[30] = if op & 1 == 0 {
                        src.wrapping_add(4)
                    } else {
                        src.wrapping_sub(4)
                    };
                }
                if bit == op >> 1 {
                    self.cpu.sys[PSW] &= !Z;
                    return;
                }
                r[29] = r[29].wrapping_add(1);
                if end {
                    break;
                }
            }
        } else {
            r[29] &= !3;
            r[26] &= 31;
            if len == 0 {
                return;
            }
            let (dst, start) = (r[29], r[26]);
            let n = len.min(32 - start);
            let mut input = self.read32(src) >> offset;
            if offset + n > 32 {
                input |= self.read32(src.wrapping_add(4)) << (32 - offset);
            }
            if op & 4 != 0 {
                input = !input;
            }
            let old = self.read32(dst);
            let bits = input << start;
            let output = match op & 3 {
                0 => old | bits,
                1 => old & bits,
                2 => old ^ bits,
                _ => bits,
            };
            let mask = (u32::MAX >> (32 - n)) << start;
            self.write32(dst, (old & !mask) | (output & mask));
            let r = &mut self.cpu.r;
            r[28] -= n;
            r[27] = (offset + n) & 31;
            r[26] = (start + n) & 31;
            if offset + n >= 32 {
                r[30] = src.wrapping_add(4);
            }
            if start + n == 32 {
                r[29] = dst.wrapping_add(4);
            }
        }
        if self.cpu.r[28] != 0 {
            self.cpu.pc = pc;
        }
    }
}
