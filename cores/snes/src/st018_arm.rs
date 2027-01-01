//! The ST018's 32-bit ARMv3 instruction set. Register banking, shifts and
//! flags use the same conventions as our GBA and DS cores. No Thumb or
//! halfword transfers. Timing follows ARM60 datasheet table 20 with no
//! memory wait states.

use super::Memory;
use savestate::state;

const N: u32 = 1 << 31;
const Z: u32 = 1 << 30;
const C: u32 = 1 << 29;
const V: u32 = 1 << 28;
const PSR: u32 = N | Z | C | V | 0xdf;
const USER: u32 = 0x10;
const FIQ: u32 = 0x11;
const SVC: u32 = 0x13;
const UNDEF: u32 = 0x1b;

fn bank(psr: u32) -> usize {
    match psr & 31 {
        FIQ => 1,
        0x12 => 2,
        SVC => 3,
        0x17 => 4,
        UNDEF => 5,
        _ => 0,
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Arm {
    r: [u32; 16],
    cpsr: u32,
    spsr: [u32; 6],
    sp_lr: [[u32; 2]; 6],
    // The set of r8-r12 not currently visible.
    fiq: [u32; 5],
    fetch: u32,
}

state!(Arm {
    r,
    cpsr,
    spsr,
    sp_lr,
    fiq,
    fetch
});

impl Arm {
    pub(super) fn reset() -> Self {
        Self {
            cpsr: SVC | 0xc0,
            ..Self::default()
        }
    }

    pub(super) fn pc(&self) -> u32 {
        self.r[15]
    }

    pub(super) fn valid_state(&self) -> bool {
        self.pc() & 3 == 0
            && self.cpsr & !PSR == 0
            && (self.cpsr & 31 == USER || bank(self.cpsr) != 0)
            && self.spsr.iter().all(|psr| psr & !PSR == 0)
    }

    fn set_psr(&mut self, value: u32) {
        let (old, new) = (bank(self.cpsr), bank(value));
        if new == 0 && value & 31 != USER {
            return;
        }
        if old != new {
            self.sp_lr[old] = [self.r[13], self.r[14]];
            [self.r[13], self.r[14]] = self.sp_lr[new];
            if old == 1 || new == 1 {
                self.fiq.swap_with_slice(&mut self.r[8..13]);
            }
        }
        self.cpsr = value & PSR;
    }

    fn exception(&mut self, mode: u32, vector: u32) -> u32 {
        self.spsr[bank(mode)] = self.cpsr;
        self.set_psr((self.cpsr & !31) | mode | 0x80);
        self.r[14] = self.r[15];
        self.r[15] = vector;
        3
    }

    fn condition(&self, cond: u32) -> bool {
        let flag = |mask| self.cpsr & mask != 0;
        let test = match cond >> 1 {
            0 => flag(Z),
            1 => flag(C),
            2 => flag(N),
            3 => flag(V),
            4 => flag(C) && !flag(Z),
            5 => flag(N) == flag(V),
            6 => flag(N) == flag(V) && !flag(Z),
            _ => true,
        };
        test ^ (cond & 1 != 0)
    }

    // r15 points to the next instruction. A source operand sees the
    // fetch stage one word further on, two for STR and register shifts.
    fn operand(&self, n: usize, late: bool) -> u32 {
        if n == 15 {
            self.pc().wrapping_add(if late { 8 } else { 4 })
        } else {
            self.r[n]
        }
    }

    fn put(&mut self, n: usize, value: u32) {
        self.r[n] = if n == 15 { value & !3 } else { value };
    }

    fn flags(&mut self, result: u32, carry: bool, overflow: bool) {
        self.cpsr = (self.cpsr & 255)
            | (result & N)
            | if result == 0 { Z } else { 0 }
            | if carry { C } else { 0 }
            | if overflow { V } else { 0 };
    }

    pub(super) fn step(&mut self, mem: &mut Memory) -> u32 {
        let pc = self.pc();
        let op = mem.read(pc, false, self.fetch);
        self.r[15] = pc.wrapping_add(4);
        self.fetch = op;
        if !self.condition(op >> 28) {
            return 1;
        }
        let rn = (op >> 16 & 15) as usize;
        let rd = (op >> 12 & 15) as usize;
        match op >> 25 & 7 {
            0 if op & 0x0fc0_00f0 == 0x90 => {
                let b = self.r[(op >> 8 & 15) as usize];
                let mut value = self.r[op as usize & 15].wrapping_mul(b);
                if op & (1 << 21) != 0 {
                    value = value.wrapping_add(self.r[rd]);
                }
                if op & (1 << 20) != 0 {
                    self.flags(value, self.cpsr & C != 0, self.cpsr & V != 0);
                }
                self.put(rn, value);
                // A Booth multiplier handles two bits per internal cycle,
                // with one final bit for a possible borrow.
                1 + (1 + (32 - b.leading_zeros()) / 2).min(16)
            }
            0 if op & 0x0fb0_0ff0 == 0x0100_0090 => {
                let addr = self.r[rn];
                let byte = op & (1 << 22) != 0;
                let data = self.load(mem, addr, byte);
                mem.write(addr, byte, self.r[op as usize & 15]);
                self.put(rd, data);
                4
            }
            0 if op & 0x90 == 0x90 => self.exception(UNDEF, 4),
            0 | 1 if op & 0x0190_0000 == 0x0100_0000 => self.status(op, rd),
            0 | 1 => self.alu(op, rn, rd),
            3 if op & 16 != 0 => self.exception(UNDEF, 4),
            2 | 3 => self.transfer(mem, op, rn, rd),
            4 => self.block(mem, op, rn),
            5 => {
                if op & (1 << 24) != 0 {
                    self.r[14] = self.pc();
                }
                let offset = ((op << 8) as i32 >> 6) as u32;
                self.r[15] = pc.wrapping_add(8).wrapping_add(offset);
                3
            }
            7 if op & (1 << 24) != 0 => self.exception(SVC, 8),
            _ => self.exception(UNDEF, 4),
        }
    }

    fn status(&mut self, op: u32, rd: usize) -> u32 {
        let mode = bank(self.cpsr);
        let saved = op & (1 << 22) != 0 && mode != 0;
        let old = if saved { self.spsr[mode] } else { self.cpsr };
        if op & (1 << 21) == 0 {
            self.put(rd, old);
        } else {
            if op & (1 << 25) == 0 && op & 0xff0 != 0 {
                return self.exception(UNDEF, 4);
            }
            let value = self.shifted(op).0;
            let mut mask = 0;
            if op & (1 << 19) != 0 {
                mask |= N | Z | C | V;
            }
            if op & (1 << 16) != 0 && mode != 0 {
                mask |= 0xdf;
            }
            let result = (old & !mask) | (value & mask);
            if saved {
                self.spsr[mode] = result;
            } else {
                self.set_psr(result);
            }
        }
        1
    }

    fn shifted(&self, op: u32) -> (u32, bool) {
        let carry = self.cpsr & C != 0;
        if op & (1 << 25) != 0 {
            let rotate = op >> 7 & 30;
            let value = (op & 255).rotate_right(rotate);
            return (value, if rotate == 0 { carry } else { value & N != 0 });
        }
        let reg = op & 16 != 0;
        let value = self.operand(op as usize & 15, reg);
        let amount = if reg {
            self.operand((op >> 8 & 15) as usize, false) & 255
        } else {
            op >> 7 & 31
        };
        let kind = op >> 5 & 3;
        if amount == 0 && (reg || kind == 0) {
            return (value, carry);
        }
        if amount == 0 && kind == 3 {
            return (value >> 1 | (u32::from(carry) << 31), value & 1 != 0);
        }
        let n = if amount == 0 { 32 } else { amount };
        match kind {
            0 => (
                value.checked_shl(n).unwrap_or(0),
                value.checked_shl(n - 1).unwrap_or(0) & N != 0,
            ),
            1 => (
                value.checked_shr(n).unwrap_or(0),
                value.checked_shr(n - 1).unwrap_or(0) & 1 != 0,
            ),
            2 => (
                ((value as i32) >> n.min(31)) as u32,
                value >> (n - 1).min(31) & 1 != 0,
            ),
            _ => {
                let rotated = value.rotate_right(n);
                (rotated, rotated & N != 0)
            }
        }
    }

    fn alu(&mut self, op: u32, rn: usize, rd: usize) -> u32 {
        let late = op & 0x0200_0010 == 16;
        let a = self.operand(rn, late);
        let (b, mut carry) = self.shifted(op);
        let mut overflow = self.cpsr & V != 0;
        let mut add = |x: u32, y: u32, c: bool| {
            let wide = u64::from(x) + u64::from(y) + u64::from(c);
            let result = wide as u32;
            carry = wide >> 32 != 0;
            overflow = (x ^ result) & (y ^ result) & N != 0;
            result
        };
        let c = self.cpsr & C != 0;
        let kind = op >> 21 & 15;
        let result = match kind {
            0 | 8 => a & b,
            1 | 9 => a ^ b,
            2 | 10 => add(a, !b, true),
            3 => add(b, !a, true),
            4 | 11 => add(a, b, false),
            5 => add(a, b, c),
            6 => add(a, !b, c),
            7 => add(b, !a, c),
            12 => a | b,
            13 => b,
            14 => a & !b,
            _ => !b,
        };
        if op & (1 << 20) != 0 {
            if rd == 15 && bank(self.cpsr) != 0 {
                self.set_psr(self.spsr[bank(self.cpsr)]);
            } else {
                self.flags(result, carry, overflow);
            }
        }
        let write = !(8..=11).contains(&kind);
        if write {
            self.put(rd, result);
        }
        1 + u32::from(late) + if write && rd == 15 { 2 } else { 0 }
    }

    fn load(&mut self, mem: &mut Memory, addr: u32, byte: bool) -> u32 {
        // The unused ARM regions return the word in the fetch stage.
        let open = if matches!(addr >> 29, 1 | 4 | 6) {
            let next = self.pc().wrapping_add(4);
            if next >> 29 == 0 {
                mem.read(next, false, self.fetch)
            } else {
                self.fetch
            }
        } else {
            self.fetch
        };
        let raw = mem.read(addr, byte, open);
        if byte {
            raw
        } else {
            raw.rotate_right((addr & 3) * 8)
        }
    }

    fn transfer(&mut self, mem: &mut Memory, op: u32, rn: usize, rd: usize) -> u32 {
        let pre = op & (1 << 24) != 0;
        let byte = op & (1 << 22) != 0;
        let load = op & (1 << 20) != 0;
        let base = self.operand(rn, false);
        let offset = if op & (1 << 25) != 0 {
            self.shifted(op & 0xfff).0
        } else {
            op & 0xfff
        };
        let end = if op & (1 << 23) != 0 {
            base.wrapping_add(offset)
        } else {
            base.wrapping_sub(offset)
        };
        let addr = if pre { end } else { base };
        let store = self.operand(rd, true);
        if !pre || op & (1 << 21) != 0 {
            self.put(rn, end);
        }
        if load {
            let value = self.load(mem, addr, byte);
            self.put(rd, value);
            if rd == 15 { 5 } else { 3 }
        } else {
            mem.write(addr, byte, store);
            2
        }
    }

    // LDM/STM with S set and no PC transfer uses the user bank. With a
    // PC load instead, restore CPSR and the register bank on return.
    fn block(&mut self, mem: &mut Memory, op: u32, rn: usize) -> u32 {
        let mut list = op & 0xffff;
        let pre = op & (1 << 24) != 0;
        let up = op & (1 << 23) != 0;
        let s = op & (1 << 22) != 0;
        let write_back = op & (1 << 21) != 0;
        let load = op & (1 << 20) != 0;
        let count = if list == 0 {
            list = 0x8000;
            16
        } else {
            list.count_ones()
        };
        let ret = load && list & 0x8000 != 0;
        let user = s && !ret;
        let base = self.operand(rn, false);
        let end = if up {
            base.wrapping_add(4 * count)
        } else {
            base.wrapping_sub(4 * count)
        };
        let mut addr = if up { base } else { end };
        if pre == up {
            addr = addr.wrapping_add(4);
        }
        let mode = bank(self.cpsr);
        let mut first = true;
        while list != 0 {
            let n = list.trailing_zeros() as usize;
            list &= list - 1;
            let data = if load {
                self.load(mem, addr & !3, false)
            } else {
                self.operand(n, true)
            };
            let reg = match n {
                8..=12 if user && mode == 1 => &mut self.fiq[n - 8],
                13 | 14 if user && mode != 0 => &mut self.sp_lr[0][n - 13],
                _ => &mut self.r[n],
            };
            if load {
                *reg = if n == 15 { data & !3 } else { data };
            } else {
                mem.write(addr & !3, false, if n == 15 { data } else { *reg });
            }
            if first && write_back && (!load || op & (1 << rn) == 0) {
                self.put(rn, end);
            }
            first = false;
            addr = addr.wrapping_add(4);
        }
        if s && ret && mode != 0 {
            self.set_psr(self.spsr[mode]);
        }
        1 + count + u32::from(load) + 2 * u32::from(ret)
    }
}
