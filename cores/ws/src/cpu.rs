//! V30MZ integer execution. Register numbers and the operation numbers
//! used by the ALU and shifter follow the instruction encoding.

use super::WonderSwan;
use savestate::state;

const AX: usize = 0;
const CX: usize = 1;
const DX: usize = 2;
const BX: usize = 3;
const SP: usize = 4;
const BP: usize = 5;
const SI: usize = 6;
const DI: usize = 7;

const ES: usize = 0;
const CS: usize = 1;
const SS: usize = 2;
const DS: usize = 3;

const CF: u16 = 1;
const PF: u16 = 4;
const AF: u16 = 16;
const ZF: u16 = 64;
const SF: u16 = 128;
const TF: u16 = 256;
const IF: u16 = 512;
const DF: u16 = 1024;
const OF: u16 = 2048;

#[derive(Clone)]
pub(super) struct Cpu {
    reg: [u16; 8],
    seg: [u16; 4],
    ip: u16,
    flags: u16,
    halted: bool,
    inhibit: bool,
    pub(super) fault: Option<(u32, u8)>,
}
state!(Cpu {
    reg,
    seg,
    ip,
    flags,
    halted,
    inhibit,
    fault
});

#[derive(Clone, Copy)]
enum Operand {
    Reg(usize),
    Mem(u16, u16),
}
use Operand::*;

fn physical(seg: u16, offset: u16) -> usize {
    ((usize::from(seg) << 4) + usize::from(offset)) & 0xfffff
}

fn mask(wide: bool) -> u16 {
    if wide { 0xffff } else { 0xff }
}

fn sign(wide: bool) -> u16 {
    if wide { 0x8000 } else { 0x80 }
}

fn sext(n: u8) -> u16 {
    n as i8 as u16
}

impl Cpu {
    pub(super) fn reset() -> Self {
        Self {
            reg: [0, 0, 0, 0, 0x2000, 0, 0, 0],
            seg: [0, 0xffff, 0, 0],
            ip: 0,
            flags: 0xf002,
            halted: false,
            inhibit: false,
            fault: None,
        }
    }

    fn get(&self, n: usize, wide: bool) -> u16 {
        if wide {
            self.reg[n]
        } else {
            (self.reg[n & 3] >> (8 * (n >> 2))) & 255
        }
    }

    fn set(&mut self, n: usize, wide: bool, value: u16) {
        if wide {
            self.reg[n] = value;
        } else {
            let shift = 8 * (n >> 2);
            let reg = &mut self.reg[n & 3];
            *reg = (*reg & !(255 << shift)) | ((value & 255) << shift);
        }
    }

    fn flag(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }

    fn set_flag(&mut self, flag: u16, value: bool) {
        if value {
            self.flags |= flag
        } else {
            self.flags &= !flag
        }
    }

    fn result_flags(&mut self, value: u16, wide: bool) {
        self.set_flag(ZF, value == 0);
        self.set_flag(SF, value & sign(wide) != 0);
        self.set_flag(PF, (value as u8).count_ones() & 1 == 0);
    }

    fn condition(&self, code: u8) -> bool {
        let lt = self.flag(SF) ^ self.flag(OF);
        let yes = match (code >> 1) & 7 {
            0 => self.flag(OF),
            1 => self.flag(CF),
            2 => self.flag(ZF),
            3 => self.flag(CF | ZF),
            4 => self.flag(SF),
            5 => self.flag(PF),
            6 => lt,
            _ => lt || self.flag(ZF),
        };
        yes ^ (code & 1 != 0)
    }

    fn alu(&mut self, kind: usize, wide: bool, a: u16, b: u16) -> u16 {
        let carry = u32::from(matches!(kind, 2 | 3) && self.flag(CF));
        let result = match kind {
            1 | 4 | 6 => {
                self.flags &= !(CF | OF | AF);
                match kind {
                    1 => a | b,
                    4 => a & b,
                    _ => a ^ b,
                }
            }
            _ => {
                let sub = matches!(kind, 3 | 5 | 7);
                let rhs = u32::from(b) + carry;
                let lhs = u32::from(a);
                let full = if sub {
                    lhs.wrapping_sub(rhs)
                } else {
                    lhs + rhs
                };
                let value = full as u16 & mask(wide);
                self.set_flag(CF, full > u32::from(mask(wide)));
                self.set_flag(AF, (a ^ b ^ value) & 16 != 0);
                let signs = if sub { a ^ b } else { !(a ^ b) };
                self.set_flag(OF, signs & (a ^ value) & sign(wide) != 0);
                value
            }
        };
        self.result_flags(result, wide);
        result
    }

    fn inc_dec(&mut self, value: u16, wide: bool, dec: bool) -> u16 {
        let carry = self.flag(CF);
        let result = self.alu(if dec { 5 } else { 0 }, wide, value, 1);
        self.set_flag(CF, carry);
        result
    }

    fn shift(&mut self, kind: usize, wide: bool, mut value: u16, count: u8) -> u16 {
        let count = count & 31;
        if count == 0 {
            return value;
        }
        let high = sign(wide);
        let original = value;
        for _ in 0..count {
            let carry = u16::from(self.flag(CF));
            let left = value & high != 0;
            let right = value & 1 != 0;
            self.set_flag(CF, if kind & 1 == 0 { left } else { right });
            value = match kind {
                0 => (value << 1) | u16::from(left),
                1 => (value >> 1) | ((value & 1) * high),
                2 => (value << 1) | carry,
                3 => (value >> 1) | (carry * high),
                4 | 6 => value << 1,
                5 => value >> 1,
                _ => (value >> 1) | (value & high),
            } & mask(wide);
        }
        if kind >= 4 {
            self.result_flags(value, wide);
        }
        if count == 1 {
            let overflow = match kind {
                1 | 3 => (value ^ (value << 1)) & high != 0,
                5 => original & high != 0,
                7 => false,
                _ => (value & high != 0) ^ self.flag(CF),
            };
            self.set_flag(OF, overflow);
        }
        value
    }

    fn adjust(&mut self, op: u8) {
        let al = self.reg[AX] as u8;
        let low = al & 15 > 9 || self.flag(AF);
        let high = al > 0x99 || self.flag(CF);
        let sub = op & 8 != 0;
        self.set_flag(AF, low);
        if op & 0x10 != 0 {
            // AAA, AAS
            if low {
                self.reg[AX] = self.reg[AX].wrapping_add_signed(if sub { -0x106 } else { 0x106 });
            }
            self.reg[AX] &= 0xff0f;
            self.set_flag(CF, low);
        } else {
            // DAA, DAS
            let correction = u8::from(low) * 6 + u8::from(high) * 0x60;
            let result = if sub {
                al.wrapping_sub(correction)
            } else {
                al.wrapping_add(correction)
            };
            self.set(AX, false, result.into());
            self.set_flag(CF, high);
            self.result_flags(result.into(), false);
        }
    }

    fn multiply(&mut self, wide: bool, signed: bool, a: u16, b: u16) -> u32 {
        let convert = |n: u16| -> i64 {
            if !signed {
                i64::from(n)
            } else if wide {
                i64::from(n as i16)
            } else {
                i64::from(n as i8)
            }
        };
        let product = convert(a) * convert(b);
        self.set_flag(CF | OF, convert(product as u16 & mask(wide)) != product);
        product as u32
    }

    // Use a wider host type so even signed MIN / -1 traps in the guest.
    fn divide(&mut self, wide: bool, signed: bool, value: u16) -> bool {
        if value == 0 {
            return false;
        }
        let ax = self.reg[AX];
        let pair = (u32::from(self.reg[DX]) << 16) | u32::from(ax);
        let (dividend, divisor, min, max) = match (wide, signed) {
            (true, true) => (
                i64::from(pair as i32),
                i64::from(value as i16),
                -32768,
                32767,
            ),
            (true, false) => (i64::from(pair), i64::from(value), 0, 65535),
            (false, true) => (i64::from(ax as i16), i64::from(value as i8), -128, 127),
            (false, false) => (i64::from(ax), i64::from(value), 0, 255),
        };
        let q = dividend / divisor;
        if !(min..=max).contains(&q) {
            return false;
        }
        self.set(AX, wide, q as u16);
        self.set(if wide { DX } else { 4 }, wide, (dividend % divisor) as u16);
        true
    }
}

impl WonderSwan {
    fn fetch(&mut self) -> u8 {
        let value = self.read(physical(self.cpu.seg[CS], self.cpu.ip));
        self.cpu.ip = self.cpu.ip.wrapping_add(1);
        value
    }

    fn fetch16(&mut self) -> u16 {
        u16::from_le_bytes([self.fetch(), self.fetch()])
    }

    fn immediate(&mut self, wide: bool) -> u16 {
        if wide {
            self.fetch16()
        } else {
            self.fetch().into()
        }
    }

    fn push(&mut self, value: u16) {
        self.cpu.reg[SP] = self.cpu.reg[SP].wrapping_sub(2);
        self.write16(physical(self.cpu.seg[SS], self.cpu.reg[SP]), value);
    }

    fn pop(&mut self) -> u16 {
        let value = self.read16(physical(self.cpu.seg[SS], self.cpu.reg[SP]));
        self.cpu.reg[SP] = self.cpu.reg[SP].wrapping_add(2);
        value
    }

    fn interrupt(&mut self, vector: u8) {
        self.push(self.cpu.flags);
        self.push(self.cpu.seg[CS]);
        self.push(self.cpu.ip);
        self.cpu.flags &= !(IF | TF);
        self.cpu.halted = false;
        let addr = usize::from(vector) * 4;
        self.cpu.ip = self.read16(addr);
        self.cpu.seg[CS] = self.read16(addr + 2);
    }

    /// The BP forms default to SS. Mode 00 r/m 110 instead contains an
    /// absolute offset and defaults to DS.
    fn modrm(&mut self, segment: Option<usize>) -> (usize, Operand) {
        let byte = self.fetch();
        let kind = usize::from((byte >> 3) & 7);
        let mode = byte >> 6;
        let rm = byte & 7;
        if mode == 3 {
            return (kind, Reg(usize::from(rm)));
        }
        let r = &self.cpu.reg;
        let (default, base) = match rm {
            0 => (DS, r[BX].wrapping_add(r[SI])),
            1 => (DS, r[BX].wrapping_add(r[DI])),
            2 => (SS, r[BP].wrapping_add(r[SI])),
            3 => (SS, r[BP].wrapping_add(r[DI])),
            4 => (DS, r[SI]),
            5 => (DS, r[DI]),
            6 if mode == 0 => (DS, self.fetch16()),
            6 => (SS, r[BP]),
            _ => (DS, r[BX]),
        };
        let displacement = match mode {
            1 => sext(self.fetch()),
            2 => self.fetch16(),
            _ => 0,
        };
        (
            kind,
            Mem(
                self.cpu.seg[segment.unwrap_or(default)],
                base.wrapping_add(displacement),
            ),
        )
    }

    fn load_operand(&self, at: Operand, wide: bool) -> u16 {
        match at {
            Reg(n) => self.cpu.get(n, wide),
            Mem(s, a) if wide => self.read16(physical(s, a)),
            Mem(s, a) => self.read(physical(s, a)).into(),
        }
    }

    fn store_operand(&mut self, at: Operand, wide: bool, value: u16) {
        match at {
            Reg(n) => self.cpu.set(n, wide, value),
            Mem(s, a) if wide => self.write16(physical(s, a), value),
            Mem(s, a) => self.write(physical(s, a), value as u8),
        }
    }

    fn in_port(&self, port: u8, wide: bool) -> u16 {
        let high = if wide {
            self.input(port.wrapping_add(1))
        } else {
            0
        };
        u16::from_le_bytes([self.input(port), high])
    }

    fn out_port(&mut self, port: u8, wide: bool, value: u16) {
        self.output(port, value as u8);
        if wide {
            self.output(port.wrapping_add(1), (value >> 8) as u8);
        }
    }

    fn string_op(&mut self, op: u8, data: u16, rep: u8, start: u16) -> u32 {
        if rep != 0 && self.cpu.reg[CX] == 0 {
            return 2;
        }
        let wide = op & 1 != 0;
        let src = Mem(data, self.cpu.reg[SI]);
        let dst = Mem(self.cpu.seg[ES], self.cpu.reg[DI]);
        let port = self.cpu.reg[DX] as u8;
        let kind = op & !1;
        let cycles = match kind {
            0x6c => {
                self.store_operand(dst, wide, self.in_port(port, wide));
                5
            }
            0x6e => {
                self.out_port(port, wide, self.load_operand(src, wide));
                5
            }
            0xa4 => {
                self.store_operand(dst, wide, self.load_operand(src, wide));
                5
            }
            0xa6 | 0xae => {
                let left = self.load_operand(if kind == 0xa6 { src } else { Reg(AX) }, wide);
                self.cpu.alu(7, wide, left, self.load_operand(dst, wide));
                if kind == 0xa6 { 6 } else { 4 }
            }
            0xaa => {
                self.store_operand(dst, wide, self.cpu.reg[AX]);
                3
            }
            _ => {
                self.cpu.set(AX, wide, self.load_operand(src, wide));
                3
            }
        };
        let step = (if wide { 2 } else { 1 }) * if self.cpu.flag(DF) { -1 } else { 1 };
        if matches!(kind, 0x6e | 0xa4 | 0xa6 | 0xac) {
            self.cpu.reg[SI] = self.cpu.reg[SI].wrapping_add_signed(step);
        }
        if !matches!(kind, 0x6e | 0xac) {
            self.cpu.reg[DI] = self.cpu.reg[DI].wrapping_add_signed(step);
        }
        if rep != 0 {
            self.cpu.reg[CX] -= 1;
            let compare = matches!(kind, 0xa6 | 0xae);
            if self.cpu.reg[CX] != 0 && (!compare || self.cpu.flag(ZF) == (rep == 0xf3)) {
                // Refetch the prefixes for the next element. This keeps REP
                // interruptible, including when it spans several frames.
                self.cpu.ip = start;
            }
        }
        cycles
    }

    fn unsupported(&mut self, ip: u16, op: u8) -> u32 {
        self.cpu.fault = Some((physical(self.cpu.seg[CS], ip) as u32, op));
        1
    }

    pub(super) fn step(&mut self) -> u32 {
        if self.cpu.fault.is_some() {
            return 64 - self.delay;
        }
        if self.io[0xb4] != 0 && self.cpu.flag(IF) && !self.cpu.inhibit {
            self.interrupt(self.input(0xb0));
            return 12;
        }
        if self.cpu.halted {
            return 64 - self.delay;
        }
        self.cpu.inhibit = false;
        let trace = self.cpu.flag(TF);
        let cycles = self.instruction();
        if trace && self.cpu.flag(TF) && !self.cpu.inhibit {
            self.interrupt(1);
            return cycles + 10;
        }
        cycles
    }

    fn instruction(&mut self) -> u32 {
        let start = self.cpu.ip;
        let mut segment = None;
        let mut rep = 0;
        let op = loop {
            let code = self.fetch();
            match code {
                0x26 | 0x2e | 0x36 | 0x3e => segment = Some(usize::from((code >> 3) & 3)),
                0xf0 => {} // LOCK, single CPU
                0xf2 | 0xf3 => rep = code,
                _ => break code,
            }
            if self.cpu.ip.wrapping_sub(start) >= 15 {
                return self.unsupported(start, code);
            }
        };
        let data = self.cpu.seg[segment.unwrap_or(DS)];
        let wide = op & 1 != 0;
        let n = usize::from(op & 7);
        match op {
            0x00..=0x3d if n < 6 => {
                let kind = usize::from(op >> 3);
                let (dst, rhs, cost) = if n < 4 {
                    let (r, rm) = self.modrm(segment);
                    let (dst, src) = if n < 2 { (rm, Reg(r)) } else { (Reg(r), rm) };
                    let cost = if matches!(rm, Reg(_)) {
                        1
                    } else if n < 2 && kind != 7 {
                        3
                    } else {
                        2
                    };
                    (dst, self.load_operand(src, wide), cost)
                } else {
                    (Reg(AX), self.immediate(wide), 1)
                };
                let result = self.cpu.alu(kind, wide, self.load_operand(dst, wide), rhs);
                if kind != 7 {
                    self.store_operand(dst, wide, result);
                }
                cost
            }
            0x06 | 0x0e | 0x16 | 0x1e => {
                self.push(self.cpu.seg[usize::from(op >> 3)]);
                2
            }
            0x07 | 0x17 | 0x1f => {
                self.cpu.seg[usize::from(op >> 3)] = self.pop();
                self.cpu.inhibit = op == 0x17;
                3
            }
            0x27 | 0x2f | 0x37 | 0x3f => {
                self.cpu.adjust(op);
                10
            }
            0x40..=0x4f => {
                self.cpu.reg[n] = self.cpu.inc_dec(self.cpu.reg[n], true, op & 8 != 0);
                1
            }
            0x50..=0x57 => {
                self.push(self.cpu.reg[n]);
                1
            }
            0x58..=0x5f => {
                self.cpu.reg[n] = self.pop();
                1
            }
            0x60 => {
                for value in self.cpu.reg {
                    self.push(value);
                }
                9
            }
            0x61 => {
                for i in (0..8).rev() {
                    let value = self.pop();
                    if i != SP {
                        self.cpu.reg[i] = value;
                    }
                }
                8
            }
            0x62 => {
                let (r, Mem(s, a)) = self.modrm(segment) else {
                    return self.unsupported(start, op);
                };
                let addr = physical(s, a);
                let range = self.read16(addr) as i16..=self.read16(addr + 2) as i16;
                if !range.contains(&(self.cpu.reg[r] as i16)) {
                    self.interrupt(5);
                    return 20;
                }
                13
            }
            0x68 | 0x6a => {
                let value = if op == 0x68 {
                    self.fetch16()
                } else {
                    sext(self.fetch())
                };
                self.push(value);
                1
            }
            0x69 | 0x6b => {
                let (r, src) = self.modrm(segment);
                let value = if op == 0x69 {
                    self.fetch16()
                } else {
                    sext(self.fetch())
                };
                self.cpu.reg[r] = self
                    .cpu
                    .multiply(true, true, self.load_operand(src, true), value)
                    as u16;
                3 + u32::from(matches!(src, Mem(..)))
            }
            0x6c..=0x6f | 0xa4..=0xa7 | 0xaa..=0xaf => self.string_op(op, data, rep, start),
            0x70..=0x7f => {
                let displacement = sext(self.fetch());
                if self.cpu.condition(op) {
                    self.cpu.ip = self.cpu.ip.wrapping_add(displacement);
                    4
                } else {
                    1
                }
            }
            0x80..=0x83 => {
                let (kind, dst) = self.modrm(segment);
                let rhs = if op == 0x83 {
                    sext(self.fetch())
                } else {
                    self.immediate(wide)
                };
                let result = self.cpu.alu(kind, wide, self.load_operand(dst, wide), rhs);
                if kind != 7 {
                    self.store_operand(dst, wide, result);
                }
                if matches!(dst, Reg(_)) {
                    1
                } else if kind == 7 {
                    2
                } else {
                    3
                }
            }
            0x84..=0x8b => {
                let (r, rm) = self.modrm(segment);
                let extra = u32::from(matches!(rm, Mem(..)));
                match op & !1 {
                    0x84 => {
                        self.cpu
                            .alu(4, wide, self.cpu.get(r, wide), self.load_operand(rm, wide));
                        1 + extra
                    }
                    0x86 => {
                        let value = self.load_operand(rm, wide);
                        self.store_operand(rm, wide, self.cpu.get(r, wide));
                        self.cpu.set(r, wide, value);
                        3 + 2 * extra
                    }
                    0x88 => {
                        self.store_operand(rm, wide, self.cpu.get(r, wide));
                        1
                    }
                    _ => {
                        self.cpu.set(r, wide, self.load_operand(rm, wide));
                        1
                    }
                }
            }
            0x8c..=0x8f => {
                let (r, rm) = self.modrm(segment);
                match op {
                    0x8c if r < 4 => self.store_operand(rm, true, self.cpu.seg[r]),
                    0x8d => {
                        let Mem(_, offset) = rm else {
                            return self.unsupported(start, op);
                        };
                        self.cpu.reg[r] = offset;
                        return 1;
                    }
                    0x8e if r < 4 && r != CS => {
                        self.cpu.seg[r] = self.load_operand(rm, true);
                        self.cpu.inhibit = r == SS;
                    }
                    0x8f if r == 0 => {
                        let value = self.pop();
                        self.store_operand(rm, true, value);
                    }
                    _ => return self.unsupported(start, op),
                }
                if matches!(rm, Reg(_)) { 2 } else { 3 }
            }
            0x90..=0x97 => {
                self.cpu.reg.swap(AX, n);
                if n == 0 { 1 } else { 3 }
            }
            0x98 => {
                self.cpu.reg[AX] = sext(self.cpu.reg[AX] as u8);
                1
            }
            0x99 => {
                self.cpu.reg[DX] = (self.cpu.reg[AX] as i16 >> 15) as u16;
                1
            }
            0x9a | 0xea => {
                let ip = self.fetch16();
                let cs = self.fetch16();
                if op == 0x9a {
                    self.push(self.cpu.seg[CS]);
                    self.push(self.cpu.ip);
                }
                self.cpu.ip = ip;
                self.cpu.seg[CS] = cs;
                if op == 0x9a { 10 } else { 7 }
            }
            0x9b => 10,
            0x9c => {
                self.push(self.cpu.flags);
                2
            }
            0x9d => {
                let flags = (self.pop() & 0x8fd5) | 0x7002;
                self.cpu.inhibit = !self.cpu.flag(IF) && flags & IF != 0;
                self.cpu.flags = flags;
                3
            }
            0x9e => {
                self.cpu.flags = (self.cpu.flags & 0xff00) | ((self.cpu.reg[AX] >> 8) & 0xd5) | 2;
                4
            }
            0x9f => {
                self.cpu.set(4, false, self.cpu.flags);
                2
            }
            0xa0..=0xa3 => {
                let mem = Mem(data, self.fetch16());
                if op & 2 == 0 {
                    self.cpu.set(AX, wide, self.load_operand(mem, wide));
                } else {
                    self.store_operand(mem, wide, self.cpu.reg[AX]);
                }
                1
            }
            0xa8 | 0xa9 => {
                let value = self.immediate(wide);
                self.cpu.alu(4, wide, self.cpu.get(AX, wide), value);
                1
            }
            0xb0..=0xbf => {
                let value = self.immediate(op & 8 != 0);
                self.cpu.set(n, op & 8 != 0, value);
                1
            }
            0xc0 | 0xc1 | 0xd0..=0xd3 => {
                let (kind, dst) = self.modrm(segment);
                let count = match op & !1 {
                    0xc0 => self.fetch(),
                    0xd0 => 1,
                    _ => self.cpu.reg[CX] as u8,
                };
                if count & 31 != 0 {
                    let result = self
                        .cpu
                        .shift(kind, wide, self.load_operand(dst, wide), count);
                    self.store_operand(dst, wide, result);
                }
                1 + 2 * u32::from(matches!(dst, Mem(..))) + 2 * u32::from(op & !1 != 0xd0)
            }
            0xc2 | 0xc3 | 0xca | 0xcb => {
                let extra = if !wide { self.fetch16() } else { 0 };
                self.cpu.ip = self.pop();
                if op & 8 != 0 {
                    self.cpu.seg[CS] = self.pop();
                }
                self.cpu.reg[SP] = self.cpu.reg[SP].wrapping_add(extra);
                if op & 8 == 0 { 6 } else { 8 }
            }
            0xc4 | 0xc5 => {
                let (r, Mem(s, a)) = self.modrm(segment) else {
                    return self.unsupported(start, op);
                };
                let addr = physical(s, a);
                self.cpu.reg[r] = self.read16(addr);
                self.cpu.seg[if op == 0xc4 { ES } else { DS }] = self.read16(addr + 2);
                6
            }
            0xc6 | 0xc7 => {
                let (0, dst) = self.modrm(segment) else {
                    return self.unsupported(start, op);
                };
                let value = self.immediate(wide);
                self.store_operand(dst, wide, value);
                1
            }
            0xc8 => {
                let locals = self.fetch16();
                let level = self.fetch() & 31;
                self.push(self.cpu.reg[BP]);
                let frame = self.cpu.reg[SP];
                for _ in 1..level {
                    self.cpu.reg[BP] = self.cpu.reg[BP].wrapping_sub(2);
                    self.push(self.read16(physical(self.cpu.seg[SS], self.cpu.reg[BP])));
                }
                if level > 0 {
                    self.push(frame);
                }
                self.cpu.reg[BP] = frame;
                self.cpu.reg[SP] = self.cpu.reg[SP].wrapping_sub(locals);
                8 + u32::from(level) * 4
            }
            0xc9 => {
                self.cpu.reg[SP] = self.cpu.reg[BP];
                self.cpu.reg[BP] = self.pop();
                2
            }
            0xcc..=0xce => {
                let vector = match op {
                    0xcc => 3,
                    0xcd => self.fetch(),
                    _ if self.cpu.flag(OF) => 4,
                    _ => return 6,
                };
                self.interrupt(vector);
                10
            }
            0xcf => {
                self.cpu.ip = self.pop();
                self.cpu.seg[CS] = self.pop();
                self.cpu.flags = (self.pop() & 0x8fd5) | 0x7002;
                10
            }
            0xd4 | 0xd5 => {
                let base = u16::from(self.fetch());
                let al = self.cpu.reg[AX] & 255;
                if op == 0xd4 {
                    if base == 0 {
                        self.interrupt(0);
                        return 16;
                    }
                    self.cpu.reg[AX] = ((al / base) << 8) | (al % base);
                } else {
                    self.cpu.reg[AX] = (al + base * (self.cpu.reg[AX] >> 8)) & 255;
                }
                self.cpu.result_flags(self.cpu.reg[AX] & 255, false);
                if op == 0xd4 { 16 } else { 6 }
            }
            0xd6 => {
                self.cpu
                    .set(AX, false, if self.cpu.flag(CF) { 255 } else { 0 });
                1
            }
            0xd7 => {
                let a = self.cpu.reg[BX].wrapping_add(self.cpu.reg[AX] & 255);
                self.cpu.set(AX, false, self.read(physical(data, a)).into());
                5
            }
            0xe0..=0xe3 => {
                let rel = sext(self.fetch());
                let take = if op == 0xe3 {
                    self.cpu.reg[CX] == 0
                } else {
                    self.cpu.reg[CX] = self.cpu.reg[CX].wrapping_sub(1);
                    self.cpu.reg[CX] != 0 && (op == 0xe2 || self.cpu.flag(ZF) == (op == 0xe1))
                };
                if take {
                    self.cpu.ip = self.cpu.ip.wrapping_add(rel);
                }
                (if op <= 0xe1 {
                    3
                } else if op == 0xe2 {
                    2
                } else {
                    1
                }) + 3 * u32::from(take)
            }
            0xe4..=0xe7 | 0xec..=0xef => {
                let port = if op & 8 == 0 {
                    self.fetch()
                } else {
                    self.cpu.reg[DX] as u8
                };
                if op & 2 == 0 {
                    self.cpu.set(AX, wide, self.in_port(port, wide));
                } else {
                    self.out_port(port, wide, self.cpu.reg[AX]);
                }
                if op & 8 == 0 { 7 } else { 5 }
            }
            0xe8 | 0xe9 | 0xeb => {
                let rel = if op == 0xeb {
                    sext(self.fetch())
                } else {
                    self.fetch16()
                };
                if op == 0xe8 {
                    self.push(self.cpu.ip);
                }
                self.cpu.ip = self.cpu.ip.wrapping_add(rel);
                if op == 0xe8 { 5 } else { 4 }
            }
            0xf4 => {
                self.cpu.halted = true;
                9
            }
            0xf5 => {
                self.cpu.flags ^= CF;
                4
            }
            0xf6 | 0xf7 => {
                let (kind, rm) = self.modrm(segment);
                let value = self.load_operand(rm, wide);
                let extra = u32::from(matches!(rm, Mem(..)));
                match kind {
                    0 | 1 => {
                        let imm = self.immediate(wide);
                        self.cpu.alu(4, wide, value, imm);
                        1 + extra
                    }
                    2 | 3 => {
                        let result = if kind == 2 {
                            !value
                        } else {
                            self.cpu.alu(5, wide, 0, value)
                        };
                        self.store_operand(rm, wide, result);
                        1 + 2 * extra
                    }
                    4 | 5 => {
                        let product =
                            self.cpu
                                .multiply(wide, kind == 5, self.cpu.get(AX, wide), value);
                        self.cpu.reg[AX] = product as u16;
                        if wide {
                            self.cpu.reg[DX] = (product >> 16) as u16;
                        }
                        3 + extra
                    }
                    _ => {
                        if !self.cpu.divide(wide, kind == 7, value) {
                            self.interrupt(0);
                        }
                        (if wide { 23 } else { 15 }) + extra + u32::from(kind == 7)
                    }
                }
            }
            0xf8..=0xfd => {
                let flag = [CF, IF, DF][(n >> 1) & 3];
                self.cpu.inhibit = op == 0xfb && !self.cpu.flag(IF);
                self.cpu.set_flag(flag, op & 1 != 0);
                4
            }
            0xfe | 0xff => {
                let (kind, rm) = self.modrm(segment);
                let value = self.load_operand(rm, wide);
                let extra = u32::from(matches!(rm, Mem(..)));
                match kind {
                    0 | 1 => {
                        let result = self.cpu.inc_dec(value, wide, kind == 1);
                        self.store_operand(rm, wide, result);
                        1 + 2 * extra
                    }
                    2 | 4 if wide => {
                        if kind == 2 {
                            self.push(self.cpu.ip);
                        }
                        self.cpu.ip = value;
                        4 + extra + u32::from(kind == 2)
                    }
                    3 | 5 if wide => {
                        let Mem(s, a) = rm else {
                            return self.unsupported(start, op);
                        };
                        let cs = self.read16(physical(s, a) + 2);
                        if kind == 3 {
                            self.push(self.cpu.seg[CS]);
                            self.push(self.cpu.ip);
                        }
                        self.cpu.seg[CS] = cs;
                        self.cpu.ip = value;
                        if kind == 3 { 12 } else { 10 }
                    }
                    6 if wide => {
                        self.push(value);
                        1 + extra
                    }
                    _ => self.unsupported(start, op),
                }
            }
            _ => self.unsupported(start, op),
        }
    }
}
