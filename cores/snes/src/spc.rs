//! Sony SPC700 instruction set. Each read, write and internal cycle goes
//! through the APU bus, so timer read side effects occur at the access.
use savestate::state;

const C: u8 = 1;
const Z: u8 = 2;
const I: u8 = 4;
const H: u8 = 8;
const B: u8 = 0x10;
const P: u8 = 0x20;
const V: u8 = 0x40;
const N: u8 = 0x80;

pub(crate) trait Bus {
    fn read(&mut self, addr: u16) -> u8;
    fn write(&mut self, addr: u16, value: u8, page_one: bool);
    fn idle(&mut self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Registers {
    pub pc: u16,
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub sp: u8,
    pub psw: u8,
}
state!(Registers {
    pc,
    a,
    x,
    y,
    sp,
    psw
});

#[derive(Clone)]
pub(crate) struct Cpu {
    pub r: Registers,
    pub halted: bool,
}
state!(Cpu { r, halted });

#[derive(Clone, Copy)]
enum Mode {
    Direct,
    DirectX,
    DirectY,
    Absolute,
    AbsoluteX,
    AbsoluteY,
    X,
    IndirectX,
    IndirectY,
}

impl Cpu {
    pub fn new() -> Self {
        Self {
            r: Registers {
                pc: 0xffc0,
                a: 0,
                x: 0,
                y: 0,
                sp: 0xef,
                psw: Z,
            },
            halted: false,
        }
    }
    fn flag(&mut self, flag: u8, set: bool) {
        self.r.psw = self.r.psw & !flag | if set { flag } else { 0 };
    }
    fn nz(&mut self, v: u8) -> u8 {
        self.flag(Z, v == 0);
        self.flag(N, v & 0x80 != 0);
        v
    }
    fn nz16(&mut self, v: u16) {
        self.flag(Z, v == 0);
        self.flag(N, v & 0x8000 != 0);
    }
    fn ya(&self) -> u16 {
        u16::from(self.r.a) | u16::from(self.r.y) << 8
    }
    fn set_ya(&mut self, v: u16) {
        self.r.a = v as u8;
        self.r.y = (v >> 8) as u8;
        self.nz16(v);
    }
    fn dp(&self, offset: u8) -> u16 {
        u16::from(offset) | if self.r.psw & P != 0 { 0x100 } else { 0 }
    }
    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let v = bus.read(self.r.pc);
        self.r.pc = self.r.pc.wrapping_add(1);
        v
    }
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch(bus);
        u16::from(lo) | u16::from(self.fetch(bus)) << 8
    }
    fn dummy(&self, bus: &mut impl Bus) {
        bus.read(self.r.pc);
    }
    fn pointer(&self, bus: &mut impl Bus, offset: u8) -> u16 {
        let lo = bus.read(self.dp(offset));
        u16::from(lo) | u16::from(bus.read(self.dp(offset.wrapping_add(1)))) << 8
    }
    fn address(&mut self, bus: &mut impl Bus, mode: Mode) -> u16 {
        use Mode::*;
        match mode {
            Direct => {
                let off = self.fetch(bus);
                self.dp(off)
            }
            DirectX | DirectY => {
                let off = self.fetch(bus);
                bus.idle();
                self.dp(off.wrapping_add(if matches!(mode, DirectX) {
                    self.r.x
                } else {
                    self.r.y
                }))
            }
            Absolute => self.fetch16(bus),
            AbsoluteX | AbsoluteY => {
                let addr = self.fetch16(bus);
                bus.idle();
                addr.wrapping_add(u16::from(if matches!(mode, AbsoluteX) {
                    self.r.x
                } else {
                    self.r.y
                }))
            }
            X => {
                self.dummy(bus);
                self.dp(self.r.x)
            }
            IndirectX => {
                let off = self.fetch(bus);
                bus.idle();
                self.pointer(bus, off.wrapping_add(self.r.x))
            }
            IndirectY => {
                let off = self.fetch(bus);
                let ptr = self.pointer(bus, off);
                bus.idle();
                ptr.wrapping_add(u16::from(self.r.y))
            }
        }
    }
    fn store(&self, bus: &mut impl Bus, addr: u16, value: u8) {
        // TEST is protected by P even for absolute-address stores.
        bus.write(addr, value, self.r.psw & P != 0);
    }
    fn push(&mut self, bus: &mut impl Bus, v: u8) {
        self.store(bus, 0x100 | u16::from(self.r.sp), v);
        self.r.sp = self.r.sp.wrapping_sub(1);
    }
    fn pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.r.sp = self.r.sp.wrapping_add(1);
        bus.read(0x100 | u16::from(self.r.sp))
    }
    fn push_pc(&mut self, bus: &mut impl Bus) {
        self.push(bus, (self.r.pc >> 8) as u8);
        self.push(bus, self.r.pc as u8);
    }
    fn pull_pc(&mut self, bus: &mut impl Bus) {
        let lo = self.pull(bus);
        self.r.pc = u16::from(lo) | u16::from(self.pull(bus)) << 8;
    }
    fn branch(&mut self, bus: &mut impl Bus, take: bool) {
        let offset = self.fetch(bus) as i8;
        if take {
            bus.idle();
            bus.idle();
            self.r.pc = self.r.pc.wrapping_add_signed(i16::from(offset));
        }
    }
    fn alu(&mut self, op: u8, lhs: u8, rhs: u8) -> u8 {
        match op {
            0 => self.nz(lhs | rhs),
            1 => self.nz(lhs & rhs),
            2 => self.nz(lhs ^ rhs),
            3 => {
                self.flag(C, lhs >= rhs);
                self.nz(lhs.wrapping_sub(rhs));
                lhs
            }
            4 | 5 => {
                let rhs = if op == 5 { !rhs } else { rhs };
                let carry = u16::from(self.r.psw & C != 0);
                let sum = u16::from(lhs) + u16::from(rhs) + carry;
                self.flag(C, sum > 255);
                self.flag(H, u16::from(lhs & 15) + u16::from(rhs & 15) + carry > 15);
                self.flag(V, (!(lhs ^ rhs) & (lhs ^ sum as u8) & 0x80) != 0);
                self.nz(sum as u8)
            }
            _ => unreachable!(),
        }
    }
    fn modify(&mut self, op: u8, value: u8) -> u8 {
        let carry = u8::from(self.r.psw & C != 0);
        let result = match op {
            0 => {
                self.flag(C, value & 0x80 != 0);
                value << 1
            }
            1 => {
                self.flag(C, value & 0x80 != 0);
                value << 1 | carry
            }
            2 => {
                self.flag(C, value & 1 != 0);
                value >> 1
            }
            3 => {
                self.flag(C, value & 1 != 0);
                value >> 1 | carry << 7
            }
            4 => value.wrapping_sub(1),
            5 => value.wrapping_add(1),
            _ => unreachable!(),
        };
        self.nz(result)
    }

    pub fn step(&mut self, bus: &mut impl Bus) {
        use Mode::*;
        // SLEEP/STOP repeat a read of the next PC and an internal cycle.
        // The S-SMP has no interrupt source, so reset is the only way out.
        if self.halted {
            self.dummy(bus);
            bus.idle();
            return;
        }
        let op = self.fetch(bus);
        let group = op >> 5;
        if group < 6
            && matches!(
                op & 0x1f,
                4 | 5 | 6 | 7 | 8 | 9 | 0x14 | 0x15 | 0x16 | 0x17 | 0x18 | 0x19
            )
        {
            let form = op & 0x1f;
            if matches!(form, 9 | 0x18 | 0x19) {
                let source = if form == 0x18 {
                    self.fetch(bus)
                } else if form == 9 {
                    let off = self.fetch(bus);
                    bus.read(self.dp(off))
                } else {
                    self.dummy(bus);
                    bus.read(self.dp(self.r.y))
                };
                let dest = if form == 0x19 {
                    self.dp(self.r.x)
                } else {
                    let off = self.fetch(bus);
                    self.dp(off)
                };
                let value = bus.read(dest);
                let result = self.alu(group, value, source);
                if group == 3 {
                    bus.idle();
                } else {
                    self.store(bus, dest, result);
                }
            } else {
                let value = if form == 8 {
                    self.fetch(bus)
                } else {
                    let mode = match form {
                        4 => Direct,
                        5 => Absolute,
                        6 => X,
                        7 => IndirectX,
                        0x14 => DirectX,
                        0x15 => AbsoluteX,
                        0x16 => AbsoluteY,
                        _ => IndirectY,
                    };
                    let addr = self.address(bus, mode);
                    bus.read(addr)
                };
                self.r.a = self.alu(group, self.r.a, value);
            }
            return;
        }
        if group < 6 && matches!(op & 0x1f, 0x0b | 0x0c | 0x1b | 0x1c) {
            if op & 0x1f == 0x1c {
                self.dummy(bus);
                self.r.a = self.modify(group, self.r.a);
            } else {
                let mode = match op & 0x1f {
                    0xb => Direct,
                    0xc => Absolute,
                    _ => DirectX,
                };
                let addr = self.address(bus, mode);
                let value = bus.read(addr);
                let result = self.modify(group, value);
                self.store(bus, addr, result);
            }
            return;
        }
        if op & 15 == 1 {
            self.dummy(bus);
            bus.idle();
            self.push_pc(bus);
            bus.idle();
            let addr = 0xffde - u16::from(op >> 4) * 2;
            let lo = bus.read(addr);
            self.r.pc = u16::from(lo) | u16::from(bus.read(addr + 1)) << 8;
            return;
        }
        if op & 15 == 2 {
            let off = self.fetch(bus);
            let addr = self.dp(off);
            let value = bus.read(addr);
            let mask = 1 << (op >> 5);
            self.store(
                bus,
                addr,
                if op & 0x10 == 0 {
                    value | mask
                } else {
                    value & !mask
                },
            );
            return;
        }
        if op & 15 == 3 {
            let off = self.fetch(bus);
            let value = bus.read(self.dp(off));
            bus.idle();
            self.branch(bus, (value & (1 << (op >> 5)) != 0) == (op & 0x10 == 0));
            return;
        }
        match op {
            0x00 => self.dummy(bus),
            0x10 => self.branch(bus, self.r.psw & N == 0),
            0x30 => self.branch(bus, self.r.psw & N != 0),
            0x50 => self.branch(bus, self.r.psw & V == 0),
            0x70 => self.branch(bus, self.r.psw & V != 0),
            0x90 => self.branch(bus, self.r.psw & C == 0),
            0xb0 => self.branch(bus, self.r.psw & C != 0),
            0xd0 => self.branch(bus, self.r.psw & Z == 0),
            0xf0 => self.branch(bus, self.r.psw & Z != 0),
            0x2f => self.branch(bus, true),
            0x2e | 0xde => {
                let addr = self.address(bus, if op == 0xde { DirectX } else { Direct });
                let v = bus.read(addr);
                bus.idle();
                self.branch(bus, self.r.a != v);
            }
            0x6e => {
                let addr = self.address(bus, Direct);
                let v = bus.read(addr).wrapping_sub(1);
                self.store(bus, addr, v);
                self.branch(bus, v != 0);
            }
            0xfe => {
                self.dummy(bus);
                bus.idle();
                self.r.y = self.r.y.wrapping_sub(1);
                self.branch(bus, self.r.y != 0);
            }
            0x20 | 0x40 | 0x60 | 0x80 | 0xa0 | 0xc0 | 0xe0 | 0xed => {
                self.dummy(bus);
                match op {
                    0x20 => self.flag(P, false),
                    0x40 => self.flag(P, true),
                    0x60 => self.flag(C, false),
                    0x80 => self.flag(C, true),
                    0xa0 => {
                        bus.idle();
                        self.flag(I, true);
                    }
                    0xc0 => {
                        bus.idle();
                        self.flag(I, false);
                    }
                    0xe0 => self.r.psw &= !(V | H),
                    _ => {
                        bus.idle();
                        self.flag(C, self.r.psw & C == 0);
                    }
                }
            }
            0x0d | 0x2d | 0x4d | 0x6d => {
                self.dummy(bus);
                let v = match op {
                    0x0d => self.r.psw,
                    0x2d => self.r.a,
                    0x4d => self.r.x,
                    _ => self.r.y,
                };
                self.push(bus, v);
                bus.idle();
            }
            0x8e | 0xae | 0xce | 0xee => {
                self.dummy(bus);
                bus.idle();
                let v = self.pull(bus);
                match op {
                    0x8e => self.r.psw = v,
                    0xae => self.r.a = v,
                    0xce => self.r.x = v,
                    _ => self.r.y = v,
                }
            }
            0x5d | 0x7d | 0x9d | 0xbd | 0xdd | 0xfd => {
                self.dummy(bus);
                match op {
                    0x5d => self.r.x = self.nz(self.r.a),
                    0x7d => self.r.a = self.nz(self.r.x),
                    0x9d => self.r.x = self.nz(self.r.sp),
                    0xbd => self.r.sp = self.r.x,
                    0xdd => self.r.a = self.nz(self.r.y),
                    _ => self.r.y = self.nz(self.r.a),
                }
            }
            0x1d | 0x3d | 0xdc | 0xfc => {
                self.dummy(bus);
                let v = if op & 1 != 0 { self.r.x } else { self.r.y };
                let v = self.nz(v.wrapping_add(if matches!(op, 0x3d | 0xfc) { 1 } else { 255 }));
                if op & 1 != 0 {
                    self.r.x = v;
                } else {
                    self.r.y = v;
                }
            }
            0x8d | 0xcd | 0xe8 => {
                let v = self.fetch(bus);
                let v = self.nz(v);
                match op {
                    0x8d => self.r.y = v,
                    0xcd => self.r.x = v,
                    _ => self.r.a = v,
                }
            }
            0xe4 | 0xe5 | 0xe6 | 0xe7 | 0xf4 | 0xf5 | 0xf6 | 0xf7 | 0xe9 | 0xf8 | 0xf9 | 0xeb
            | 0xec | 0xfb => {
                let mode = match op {
                    0xe4 | 0xeb | 0xf8 => Direct,
                    0xe5 | 0xe9 | 0xec => Absolute,
                    0xe6 => X,
                    0xe7 => IndirectX,
                    0xf4 | 0xfb => DirectX,
                    0xf9 => DirectY,
                    0xf5 => AbsoluteX,
                    0xf6 => AbsoluteY,
                    _ => IndirectY,
                };
                let addr = self.address(bus, mode);
                let v = bus.read(addr);
                let v = self.nz(v);
                match op {
                    0xe9 | 0xf8 | 0xf9 => self.r.x = v,
                    0xeb | 0xec | 0xfb => self.r.y = v,
                    _ => self.r.a = v,
                }
            }
            0xc4 | 0xc5 | 0xc6 | 0xc7 | 0xd4 | 0xd5 | 0xd6 | 0xd7 | 0xc9 | 0xd8 | 0xd9 | 0xcb
            | 0xcc | 0xdb => {
                let mode = match op {
                    0xc4 | 0xcb | 0xd8 => Direct,
                    0xc5 | 0xc9 | 0xcc => Absolute,
                    0xc6 => X,
                    0xc7 => IndirectX,
                    0xd4 | 0xdb => DirectX,
                    0xd9 => DirectY,
                    0xd5 => AbsoluteX,
                    0xd6 => AbsoluteY,
                    _ => IndirectY,
                };
                let addr = self.address(bus, mode);
                bus.read(addr);
                let v = match op {
                    0xc9 | 0xd8 | 0xd9 => self.r.x,
                    0xcb | 0xcc | 0xdb => self.r.y,
                    _ => self.r.a,
                };
                self.store(bus, addr, v);
            }
            0xaf | 0xbf => {
                self.dummy(bus);
                let addr = self.dp(self.r.x);
                if op == 0xaf {
                    bus.idle();
                    self.store(bus, addr, self.r.a);
                } else {
                    let v = bus.read(addr);
                    self.r.a = self.nz(v);
                    bus.idle();
                }
                self.r.x = self.r.x.wrapping_add(1);
            }
            0x8f => {
                let value = self.fetch(bus);
                let addr = self.address(bus, Direct);
                bus.read(addr);
                self.store(bus, addr, value);
            }
            0xfa => {
                let src = self.address(bus, Direct);
                let value = bus.read(src);
                let dest = self.address(bus, Direct);
                self.store(bus, dest, value);
            }
            0xba | 0xda | 0x5a | 0x7a | 0x9a => {
                let off = self.fetch(bus);
                let addr = self.dp(off);
                let next = self.dp(off.wrapping_add(1));
                let lo = bus.read(addr);
                if op == 0xda {
                    self.store(bus, addr, self.r.a);
                    self.store(bus, next, self.r.y);
                } else {
                    if op != 0x5a {
                        bus.idle();
                    }
                    let value = u16::from(lo) | u16::from(bus.read(next)) << 8;
                    match op {
                        0xba => self.set_ya(value),
                        0x5a => {
                            self.flag(C, self.ya() >= value);
                            self.nz16(self.ya().wrapping_sub(value));
                        }
                        _ => {
                            let lhs = u32::from(self.ya());
                            let rhs = u32::from(if op == 0x9a { !value } else { value });
                            let carry = u32::from(op == 0x9a);
                            let sum = lhs + rhs + carry;
                            self.flag(C, sum > 0xffff);
                            self.flag(H, (lhs & 0xfff) + (rhs & 0xfff) + carry > 0xfff);
                            self.flag(V, (!(lhs ^ rhs) & (lhs ^ sum) & 0x8000) != 0);
                            self.set_ya(sum as u16);
                        }
                    }
                }
            }
            0x1a | 0x3a => {
                let off = self.fetch(bus);
                let addr = self.dp(off);
                let next = self.dp(off.wrapping_add(1));
                let lo = bus.read(addr);
                let adjusted = u16::from(lo).wrapping_add(if op == 0x3a { 1 } else { 0xffff });
                self.store(bus, addr, adjusted as u8);
                let hi = bus.read(next);
                let result = (u16::from(hi) << 8).wrapping_add(adjusted);
                self.store(bus, next, (result >> 8) as u8);
                self.nz16(result);
            }
            0x1e | 0x3e | 0x5e | 0x7e | 0xad | 0xc8 => {
                let value = if matches!(op, 0xad | 0xc8) {
                    self.fetch(bus)
                } else {
                    let addr = self.address(
                        bus,
                        if matches!(op, 0x3e | 0x7e) {
                            Direct
                        } else {
                            Absolute
                        },
                    );
                    bus.read(addr)
                };
                self.alu(
                    3,
                    if matches!(op, 0x5e | 0x7e | 0xad) {
                        self.r.y
                    } else {
                        self.r.x
                    },
                    value,
                );
            }
            0x0a | 0x2a | 0x4a | 0x6a | 0x8a | 0xaa | 0xca | 0xea => {
                let bits = self.fetch16(bus);
                let addr = bits & 0x1fff;
                let mask = 1 << (bits >> 13);
                let value = bus.read(addr);
                let bit = value & mask != 0;
                let c = self.r.psw & C != 0;
                match op {
                    0x0a => {
                        bus.idle();
                        self.flag(C, c | bit);
                    }
                    0x2a => {
                        bus.idle();
                        self.flag(C, c | !bit);
                    }
                    0x4a => self.flag(C, c & bit),
                    0x6a => self.flag(C, c & !bit),
                    0x8a => {
                        bus.idle();
                        self.flag(C, c ^ bit);
                    }
                    0xaa => self.flag(C, bit),
                    0xca => {
                        bus.idle();
                        self.store(bus, addr, value & !mask | if c { mask } else { 0 });
                    }
                    _ => self.store(bus, addr, value ^ mask),
                }
            }
            0x0e | 0x4e => {
                let addr = self.fetch16(bus);
                let value = bus.read(addr);
                self.nz(self.r.a.wrapping_sub(value));
                bus.read(addr);
                self.store(
                    bus,
                    addr,
                    if op == 0x0e {
                        value | self.r.a
                    } else {
                        value & !self.r.a
                    },
                );
            }
            0x1f => {
                let ptr = self.fetch16(bus).wrapping_add(u16::from(self.r.x));
                bus.idle();
                let lo = bus.read(ptr);
                self.r.pc = u16::from(lo) | u16::from(bus.read(ptr.wrapping_add(1))) << 8;
            }
            0x5f => self.r.pc = self.fetch16(bus),
            0x3f => {
                let dest = self.fetch16(bus);
                bus.idle();
                self.push_pc(bus);
                bus.idle();
                bus.idle();
                self.r.pc = dest;
            }
            0x4f => {
                let dest = 0xff00 | u16::from(self.fetch(bus));
                bus.idle();
                self.push_pc(bus);
                bus.idle();
                self.r.pc = dest;
            }
            0x6f | 0x7f => {
                self.dummy(bus);
                bus.idle();
                if op == 0x7f {
                    self.r.psw = self.pull(bus);
                }
                self.pull_pc(bus);
            }
            0x0f => {
                self.dummy(bus);
                self.push_pc(bus);
                self.push(bus, self.r.psw);
                bus.idle();
                let lo = bus.read(0xffde);
                self.r.pc = u16::from(lo) | u16::from(bus.read(0xffdf)) << 8;
                self.flag(B, true);
                self.flag(I, false);
            }
            0xcf => {
                self.dummy(bus);
                for _ in 0..7 {
                    bus.idle();
                }
                let v = u16::from(self.r.a) * u16::from(self.r.y);
                self.r.a = v as u8;
                self.r.y = self.nz((v >> 8) as u8);
            }
            0x9e => {
                self.dummy(bus);
                for _ in 0..10 {
                    bus.idle();
                }
                self.flag(H, self.r.y & 15 >= self.r.x & 15);
                let mut temp = u32::from(self.ya());
                let divisor = u32::from(self.r.x) << 9;
                for _ in 0..9 {
                    temp <<= 1;
                    if temp & 0x20000 != 0 {
                        temp ^= 0x20001;
                    }
                    if temp >= divisor {
                        temp ^= 1;
                    }
                    if temp & 1 != 0 {
                        temp = temp.wrapping_sub(divisor) & 0x1ffff;
                    }
                }
                self.flag(V, temp & 0x100 != 0);
                self.r.a = self.nz(temp as u8);
                self.r.y = (temp >> 9) as u8;
            }
            0x9f => {
                self.dummy(bus);
                for _ in 0..3 {
                    bus.idle();
                }
                self.r.a = self.nz(self.r.a.rotate_left(4));
            }
            0xbe | 0xdf => {
                self.dummy(bus);
                bus.idle();
                let mut a = self.r.a;
                if op == 0xdf {
                    if self.r.psw & C != 0 || a > 0x99 {
                        a = a.wrapping_add(0x60);
                        self.flag(C, true);
                    }
                    if self.r.psw & H != 0 || a & 15 > 9 {
                        a = a.wrapping_add(6);
                    }
                } else {
                    if self.r.psw & C == 0 || a > 0x99 {
                        a = a.wrapping_sub(0x60);
                        self.flag(C, false);
                    }
                    if self.r.psw & H == 0 || a & 15 > 9 {
                        a = a.wrapping_sub(6);
                    }
                }
                self.r.a = self.nz(a);
            }
            0xef | 0xff => {
                self.dummy(bus);
                bus.idle();
                self.halted = true;
            }
            _ => unreachable!("all SPC700 opcodes decoded: {op:02x}"),
        }
    }
}

#[cfg(test)]
#[path = "spc_tests.rs"]
mod tests;
