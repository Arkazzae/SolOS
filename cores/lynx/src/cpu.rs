//! Mikey's CMOS 65SC02. Bus transfers happen at instruction boundaries.

use super::Lynx;
use savestate::state;

const N: u8 = 0x80;
const V: u8 = 0x40;
const U: u8 = 0x20;
const B: u8 = 0x10;
const D: u8 = 8;
const I: u8 = 4;
const Z: u8 = 2;
const C: u8 = 1;

#[derive(Clone)]
pub(super) struct Cpu {
    pc: u16,
    sp: u8,
    a: u8,
    x: u8,
    y: u8,
    p: u8,
}

state!(Cpu { pc, sp, a, x, y, p });

impl Cpu {
    pub fn new(pc: u16) -> Self {
        Self {
            pc,
            sp: 0xff,
            a: 0,
            x: 0,
            y: 0,
            p: U | I,
        }
    }

    fn set(&mut self, bit: u8, value: bool) {
        self.p = (self.p & !bit) | if value { bit } else { 0 };
    }

    fn nz(&mut self, value: u8) -> u8 {
        self.p = (self.p & !(N | Z)) | (value & N) | if value == 0 { Z } else { 0 };
        value
    }

    fn cmp(&mut self, left: u8, right: u8) {
        self.set(C, left >= right);
        self.nz(left.wrapping_sub(right));
    }

    fn adc(&mut self, value: u8) {
        let carry = u16::from(self.p & C);
        let a = u16::from(self.a);
        let b = u16::from(value);
        let mut sum = a + b + carry;
        if self.p & D != 0 {
            let lo = (a & 15) + (b & 15) + carry;
            let adjusted = if lo > 9 { 16 + ((lo + 6) & 15) } else { lo };
            sum = (a & 0xf0) + (b & 0xf0) + adjusted;
        }
        self.set(V, (a ^ sum) & !(a ^ b) & 0x80 != 0);
        if self.p & D != 0 && sum > 0x99 {
            sum += 0x60;
        }
        self.set(C, sum > 255);
        self.a = self.nz(sum as u8);
    }

    fn sbc(&mut self, value: u8) {
        let borrow = i16::from(self.p & C == 0);
        let a = i16::from(self.a);
        let b = i16::from(value);
        let diff = a - b - borrow;
        self.set(V, (a ^ b) & (a ^ diff) & 0x80 != 0);
        self.set(C, diff >= 0);
        let mut corrected = diff;
        if self.p & D != 0 {
            if (a & 15) - (b & 15) < borrow {
                corrected -= 6;
            }
            if diff < 0 {
                corrected -= 0x60;
            }
        }
        self.a = self.nz(corrected as u8);
    }

    fn modify(&mut self, op: u8, value: u8) -> u8 {
        let carry = self.p & C;
        let result = match op >> 5 {
            0 | 1 => {
                self.set(C, value & 0x80 != 0);
                value << 1 | if op & 0x20 != 0 { carry } else { 0 }
            }
            2 | 3 => {
                self.set(C, value & 1 != 0);
                value >> 1 | if op & 0x20 != 0 { carry << 7 } else { 0 }
            }
            6 => value.wrapping_sub(1),
            _ => value.wrapping_add(1),
        };
        self.nz(result)
    }
}

fn crossed(a: u16, b: u16) -> bool {
    (a ^ b) & 0xff00 != 0
}

impl Lynx {
    fn fetch(&mut self) -> u8 {
        let value = self.read(self.cpu.pc);
        self.cpu.pc = self.cpu.pc.wrapping_add(1);
        value
    }

    fn fetch_word(&mut self) -> u16 {
        u16::from_le_bytes([self.fetch(), self.fetch()])
    }

    fn word(&self, addr: u16) -> u16 {
        u16::from_le_bytes([self.read(addr), self.read(addr.wrapping_add(1))])
    }

    fn zp_pointer(&self, addr: u8) -> u16 {
        u16::from_le_bytes([
            self.ram[addr as usize],
            self.ram[addr.wrapping_add(1) as usize],
        ])
    }

    fn push(&mut self, value: u8) {
        self.ram[0x100 + self.cpu.sp as usize] = value;
        self.cpu.sp = self.cpu.sp.wrapping_sub(1);
    }

    fn pop(&mut self) -> u8 {
        self.cpu.sp = self.cpu.sp.wrapping_add(1);
        self.ram[0x100 + self.cpu.sp as usize]
    }

    fn push_word(&mut self, value: u16) {
        let [lo, hi] = value.to_le_bytes();
        self.push(hi);
        self.push(lo);
    }

    fn interrupt(&mut self, brk: bool) -> u8 {
        self.push_word(self.cpu.pc);
        self.push(self.cpu.p | U | if brk { B } else { 0 });
        self.cpu.p = (self.cpu.p | I) & !D;
        self.cpu.pc = self.word(0xfffe);
        7
    }

    fn branch(&mut self, taken: bool) -> u8 {
        let offset = self.fetch() as i8;
        if !taken {
            return 2;
        }
        let old = self.cpu.pc;
        self.cpu.pc = old.wrapping_add_signed(i16::from(offset));
        3 + u8::from(crossed(old, self.cpu.pc))
    }

    pub(super) fn step(&mut self) -> u8 {
        if self.cpu.p & I == 0 && self.mikey.irq() {
            return self.interrupt(false);
        }
        let op = self.fetch();
        match op {
            0x00 => {
                self.fetch();
                return self.interrupt(true);
            }
            0x20 => {
                let target = self.fetch_word();
                self.push_word(self.cpu.pc.wrapping_sub(1));
                self.cpu.pc = target;
                return 6;
            }
            0x40 => {
                self.cpu.p = (self.pop() & !B) | U;
                self.cpu.pc = u16::from_le_bytes([self.pop(), self.pop()]);
                return 6;
            }
            0x60 => {
                self.cpu.pc = u16::from_le_bytes([self.pop(), self.pop()]).wrapping_add(1);
                return 6;
            }
            0x4c => {
                self.cpu.pc = self.fetch_word();
                return 3;
            }
            0x6c | 0x7c => {
                let index = if op == 0x7c { self.cpu.x } else { 0 };
                let ptr = self.fetch_word().wrapping_add(u16::from(index));
                self.cpu.pc = self.word(ptr);
                return 6;
            }
            0x80 => return self.branch(true),
            _ if op & 0x1f == 0x10 => {
                let flag = [N, V, C, Z][usize::from(op >> 6)];
                return self.branch((self.cpu.p & flag != 0) == (op & 0x20 != 0));
            }
            0x08 | 0x48 | 0x5a | 0xda => {
                self.push(match op {
                    0x08 => self.cpu.p | B | U,
                    0x48 => self.cpu.a,
                    0x5a => self.cpu.y,
                    _ => self.cpu.x,
                });
                return 3;
            }
            0x28 | 0x68 | 0x7a | 0xfa => {
                let value = self.pop();
                match op {
                    0x28 => self.cpu.p = (value & !B) | U,
                    0x68 => self.cpu.a = self.cpu.nz(value),
                    0x7a => self.cpu.y = self.cpu.nz(value),
                    _ => self.cpu.x = self.cpu.nz(value),
                }
                return 4;
            }
            0x18 | 0x38 => self.cpu.set(C, op == 0x38),
            0x58 | 0x78 => self.cpu.set(I, op == 0x78),
            0xd8 | 0xf8 => self.cpu.set(D, op == 0xf8),
            0xb8 => self.cpu.p &= !V,
            0x88 => self.cpu.y = self.cpu.nz(self.cpu.y.wrapping_sub(1)),
            0xc8 => self.cpu.y = self.cpu.nz(self.cpu.y.wrapping_add(1)),
            0xca => self.cpu.x = self.cpu.nz(self.cpu.x.wrapping_sub(1)),
            0xe8 => self.cpu.x = self.cpu.nz(self.cpu.x.wrapping_add(1)),
            0x1a => self.cpu.a = self.cpu.nz(self.cpu.a.wrapping_add(1)),
            0x3a => self.cpu.a = self.cpu.nz(self.cpu.a.wrapping_sub(1)),
            0x8a => self.cpu.a = self.cpu.nz(self.cpu.x),
            0x98 => self.cpu.a = self.cpu.nz(self.cpu.y),
            0x9a => self.cpu.sp = self.cpu.x,
            0xa8 => self.cpu.y = self.cpu.nz(self.cpu.a),
            0xaa => self.cpu.x = self.cpu.nz(self.cpu.a),
            0xba => self.cpu.x = self.cpu.nz(self.cpu.sp),
            0x0a | 0x2a | 0x4a | 0x6a => self.cpu.a = self.cpu.modify(op, self.cpu.a),
            0xea => {}
            // Reserved CMOS opcodes. This CPU has neither Rockwell bit
            // operations nor the WDC WAI and STP instructions.
            0x02 | 0x22 | 0x42 | 0x62 | 0x82 | 0xc2 | 0xe2 => {
                self.fetch();
            }
            0x44 | 0x54 | 0xd4 | 0xf4 => {
                self.fetch();
                return if op == 0x44 { 3 } else { 4 };
            }
            0x5c | 0xdc | 0xfc => {
                self.fetch_word();
                return if op == 0x5c { 8 } else { 4 };
            }
            _ if op & 3 == 3 => return 1,
            _ => return self.operand(op),
        }
        2
    }

    // Decode the address once, before choosing a read, write, or RMW cycle.
    fn operand(&mut self, op: u8) -> u8 {
        let (addr, mut cycles) = match op & 0x1f {
            0 | 2 | 9 => {
                let pc = self.cpu.pc;
                self.cpu.pc = pc.wrapping_add(1);
                (pc, 2)
            }
            1 => {
                let zp = self.fetch().wrapping_add(self.cpu.x);
                (self.zp_pointer(zp), 6)
            }
            4..=6 => (u16::from(self.fetch()), 3),
            0x14 if op == 0x14 => (u16::from(self.fetch()), 3),
            0x0c..=0x0e => (self.fetch_word(), 4),
            0x1c if matches!(op, 0x1c | 0x9c) => (self.fetch_word(), 4),
            0x11 => {
                let zp = self.fetch();
                let base = self.zp_pointer(zp);
                let addr = base.wrapping_add(u16::from(self.cpu.y));
                (addr, 5 + u8::from(op == 0x91 || crossed(base, addr)))
            }
            0x12 => {
                let zp = self.fetch();
                (self.zp_pointer(zp), 5)
            }
            0x14..=0x16 => {
                let index = if matches!(op, 0x96 | 0xb6) {
                    self.cpu.y
                } else {
                    self.cpu.x
                };
                (u16::from(self.fetch().wrapping_add(index)), 4)
            }
            _ => {
                let base = self.fetch_word();
                let index = if op & 0x1f == 0x19 || op == 0xbe {
                    self.cpu.y
                } else {
                    self.cpu.x
                };
                let addr = base.wrapping_add(u16::from(index));
                let extra = matches!(op, 0x99 | 0x9d | 0x9e | 0xde | 0xfe) || crossed(base, addr);
                (addr, 4 + u8::from(extra))
            }
        };

        let store = match op {
            0x64 | 0x74 | 0x9c | 0x9e => Some(0),
            0x84 | 0x8c | 0x94 => Some(self.cpu.y),
            0x86 | 0x8e | 0x96 => Some(self.cpu.x),
            0x81 | 0x85 | 0x8d | 0x91 | 0x92 | 0x95 | 0x99 | 0x9d => Some(self.cpu.a),
            _ => None,
        };
        if let Some(value) = store {
            self.write(addr, value);
            return cycles;
        }

        let value = self.read(addr);
        let cpu = &mut self.cpu;
        match op {
            0x04 | 0x0c | 0x14 | 0x1c => {
                cpu.set(Z, cpu.a & value == 0);
                let result = if op & 0x10 == 0 {
                    value | cpu.a
                } else {
                    value & !cpu.a
                };
                self.write(addr, result);
                cycles += 2;
            }
            0x24 | 0x2c | 0x34 | 0x3c | 0x89 => {
                cpu.set(Z, cpu.a & value == 0);
                if op != 0x89 {
                    cpu.p = (cpu.p & !(N | V)) | (value & (N | V));
                }
            }
            0xa0 | 0xa4 | 0xac | 0xb4 | 0xbc => cpu.y = cpu.nz(value),
            0xa2 | 0xa6 | 0xae | 0xb6 | 0xbe => cpu.x = cpu.nz(value),
            0xc0 | 0xc4 | 0xcc => cpu.cmp(cpu.y, value),
            0xe0 | 0xe4 | 0xec => cpu.cmp(cpu.x, value),
            _ if op & 3 == 1 || op & 0x1f == 0x12 => match op >> 5 {
                0 => cpu.a = cpu.nz(cpu.a | value),
                1 => cpu.a = cpu.nz(cpu.a & value),
                2 => cpu.a = cpu.nz(cpu.a ^ value),
                3 | 7 => {
                    cycles += u8::from(cpu.p & D != 0);
                    if op < 0x80 {
                        cpu.adc(value);
                    } else {
                        cpu.sbc(value);
                    }
                }
                5 => cpu.a = cpu.nz(value),
                _ => cpu.cmp(cpu.a, value),
            },
            _ => {
                let result = cpu.modify(op, value);
                self.write(addr, result);
                cycles += 2;
            }
        }
        cycles
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_add_and_subtract_all_valid_bcd_inputs() {
        let bcd = |n: i16| ((n / 10) << 4 | (n % 10)) as u8;
        let mut cpu = Cpu::new(0);
        for a in 0..100 {
            for b in 0..100 {
                for carry in 0..=1 {
                    cpu.p = D | carry as u8;
                    cpu.a = bcd(a);
                    cpu.adc(bcd(b));
                    let sum = a + b + carry;
                    assert_eq!(cpu.a, bcd(sum % 100));
                    assert_eq!(cpu.p & C != 0, sum >= 100);
                    assert_eq!(cpu.p & Z != 0, cpu.a == 0);
                    assert_eq!(cpu.p & N, cpu.a & N);

                    cpu.p = D | carry as u8;
                    cpu.a = bcd(a);
                    cpu.sbc(bcd(b));
                    let diff = a - b - (1 - carry);
                    assert_eq!(cpu.a, bcd(diff.rem_euclid(100)));
                    assert_eq!(cpu.p & C != 0, diff >= 0);
                    assert_eq!(cpu.p & Z != 0, cpu.a == 0);
                    assert_eq!(cpu.p & N, cpu.a & N);
                }
            }
        }
    }

    #[test]
    fn indexed_and_branch_page_crossings_and_subroutine_timing() {
        let mut m = Lynx::new(b"\x80\x08\x02\x00\x00\x0bBS93\xea").unwrap();
        m.ram[0x200..0x20b]
            .copy_from_slice(&[0xa2, 1, 0xbd, 0xff, 0x10, 0x9d, 0xff, 0x11, 0x20, 0xfe, 2]);
        m.ram[0x1100] = 0x80;
        m.ram[0x2fe..0x300].copy_from_slice(&[0x30, 0xf0]); // BMI $02f0
        m.ram[0x2f0] = 0x60;
        for cycles in [2, 5, 5, 6, 4, 6] {
            assert_eq!(m.step(), cycles);
        }
        assert_eq!(m.ram[0x1200], 0x80);
        assert_eq!(m.cpu.pc, 0x20b);
        assert_eq!(m.cpu.sp, 0xff);
    }
}
