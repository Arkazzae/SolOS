//! Translate at most four unprefixed 32-bit instructions. At most one RAM
//! input is allowed, and only on the first instruction. It can therefore be
//! checked before committing any CPU changes. There are no guest stores.

use super::{Cpu, WINDOW};
use crate::cpu::{CF, EAX, EBP, ESP, OF, PF, SF, ZF};
use crate::fpu::Ext80;
use std::mem::offset_of;

#[derive(Clone, Copy)]
pub(super) struct Address {
    base: Option<u8>,
    index: Option<u8>,
    shift: u8,
    displacement: u32,
}

impl Address {
    pub fn resolve(self, cpu: &Cpu) -> u32 {
        let reg = |index: u8| cpu.regs[usize::from(index)];
        self.base
            .map_or(0, reg)
            .wrapping_add(self.index.map_or(0, reg) << self.shift)
            .wrapping_add(self.displacement)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Block {
    pub count: u32,
    pub span: u32,
    pub read: Option<Address>,
    pub wide: bool,
    pub mmx: bool,
}

#[derive(Clone, Copy)]
enum Input {
    Reg(usize),
    Imm(u32),
    Ram(Address),
}

#[derive(Clone, Copy)]
enum Alu {
    Add,
    Or,
    And,
    Sub,
    Xor,
    Cmp,
    Test,
}

impl Alu {
    fn group(index: usize) -> Option<Self> {
        Some(match index {
            0 => Self::Add,
            1 => Self::Or,
            4 => Self::And,
            5 => Self::Sub,
            6 => Self::Xor,
            7 => Self::Cmp,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
enum Op {
    Mov(usize, Input),
    Binary(Alu, Input, Input),
    Branch(Option<u8>, u32),
    Shr(usize, u8),
    Mmx(Mmx),
    Pop(usize),
    Leave,
    Ret,
}

#[derive(Clone, Copy)]
enum Mmx {
    Movq(usize, Input),
    Paddw(usize, Input),
    Psraw(usize, u8),
    Packuswb(usize, usize),
    Pextrw(usize, usize, u8),
}

impl Op {
    fn read(self) -> Option<Address> {
        match self {
            Op::Mmx(Mmx::Movq(_, Input::Ram(addr)) | Mmx::Paddw(_, Input::Ram(addr)))
            | Op::Mov(_, Input::Ram(addr))
            | Op::Binary(_, Input::Ram(addr), _)
            | Op::Binary(_, _, Input::Ram(addr)) => Some(addr),
            Op::Pop(_) | Op::Ret | Op::Leave => Some(Address {
                base: Some(if matches!(self, Op::Leave) {
                    EBP as u8
                } else {
                    ESP as u8
                }),
                index: None,
                shift: 0,
                displacement: 0,
            }),
            _ => None,
        }
    }

    fn binary(alu: Alu, dst: Input, src: Input) -> Option<Self> {
        if !matches!(dst, Input::Reg(_)) && !matches!(alu, Alu::Cmp | Alu::Test) {
            return None;
        }
        Some(Self::Binary(alu, dst, src))
    }
}

struct Decoder<'a>(&'a [u8]);

impl Decoder<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(first)
    }

    fn signed_byte(&mut self) -> Option<u32> {
        Some(self.byte()? as i8 as i32 as u32)
    }

    fn dword(&mut self) -> Option<u32> {
        let (bytes, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*bytes))
    }

    fn modrm(&mut self) -> Option<(usize, Input)> {
        let b = self.byte()?;
        let (mode, reg, rm) = (b >> 6, usize::from((b >> 3) & 7), usize::from(b & 7));
        if mode == 3 {
            return Some((reg, Input::Reg(rm)));
        }
        let (base, index, shift) = if rm == ESP {
            let sib = self.byte()?;
            let index = (sib >> 3) & 7;
            (sib & 7, (index != ESP as u8).then_some(index), sib >> 6)
        } else {
            (rm as u8, None, 0)
        };
        let absolute = mode == 0 && base == EBP as u8;
        let displacement = match mode {
            0 if !absolute => 0,
            1 => self.signed_byte()?,
            _ => self.dword()?,
        };
        let addr = Address {
            base: (!absolute).then_some(base),
            index,
            shift,
            displacement,
        };
        Some((reg, Input::Ram(addr)))
    }

    fn instruction(&mut self) -> Option<Op> {
        use Input::{Imm, Reg};
        let op = self.byte()?;
        match op {
            0x01..=0x3d if matches!(op & 7, 1 | 3 | 5) => {
                let alu = Alu::group(usize::from(op >> 3))?;
                if op & 7 == 5 {
                    return Op::binary(alu, Reg(EAX), Imm(self.dword()?));
                }
                let (reg, rm) = self.modrm()?;
                if op & 2 == 0 {
                    Op::binary(alu, rm, Reg(reg))
                } else {
                    Op::binary(alu, Reg(reg), rm)
                }
            }
            0x58..=0x5f => Some(Op::Pop(usize::from(op & 7))),
            0x81 | 0x83 => {
                let (group, rm) = self.modrm()?;
                let immediate = if op == 0x83 {
                    self.signed_byte()?
                } else {
                    self.dword()?
                };
                Op::binary(Alu::group(group)?, rm, Imm(immediate))
            }
            0x85 => {
                let (reg, rm) = self.modrm()?;
                Op::binary(Alu::Test, rm, Reg(reg))
            }
            0x89 => {
                let (reg, Reg(rm)) = self.modrm()? else {
                    return None;
                };
                Some(Op::Mov(rm, Reg(reg)))
            }
            0x8b => {
                let (reg, rm) = self.modrm()?;
                Some(Op::Mov(reg, rm))
            }
            0xa1 => Some(Op::Mov(
                EAX,
                Input::Ram(Address {
                    base: None,
                    index: None,
                    shift: 0,
                    displacement: self.dword()?,
                }),
            )),
            0xb8..=0xbf => Some(Op::Mov(usize::from(op & 7), Imm(self.dword()?))),
            0xc1 => {
                let (5, Reg(dst)) = self.modrm()? else {
                    return None;
                };
                let n = self.byte()? & 31;
                (n != 0).then_some(Op::Shr(dst, n))
            }
            0xc3 => Some(Op::Ret),
            0xc9 => Some(Op::Leave),
            0x70..=0x7f => Some(Op::Branch(Some(op & 15), self.signed_byte()?)),
            0x0f => {
                let second = self.byte()?;
                if (0x80..=0x8f).contains(&second) {
                    return Some(Op::Branch(Some(second & 15), self.dword()?));
                }
                let (reg, rm) = self.modrm()?;
                Some(Op::Mmx(match (second, rm) {
                    (0x6f, src) => Mmx::Movq(reg, src),
                    (0x7f, Reg(dst)) => Mmx::Movq(dst, Reg(reg)),
                    (0xfd, src) => Mmx::Paddw(reg, src),
                    (0x71, Reg(dst)) if reg == 4 => Mmx::Psraw(dst, self.byte()?.min(16)),
                    (0x67, Reg(src)) => Mmx::Packuswb(reg, src),
                    (0xc5, Reg(src)) => Mmx::Pextrw(reg, src, self.byte()? & 3),
                    _ => return None,
                }))
            }
            0xe9 => Some(Op::Branch(None, self.dword()?)),
            0xeb => Some(Op::Branch(None, self.signed_byte()?)),
            _ => None,
        }
    }
}

// x0 points at Cpu, w1 is the checked RAM value. w2..w6 are scratch.
// All register fields and CPU offsets below are compile-time selections,
// never words copied from the guest as host instructions.
struct Emitter(Vec<u32>);

const FLAGS: usize = offset_of!(Cpu, eflags);
const EIP: usize = offset_of!(Cpu, eip);

fn reg_offset(reg: usize) -> usize {
    assert!(reg < 8);
    offset_of!(Cpu, regs) + reg * 4
}

impl Emitter {
    fn load(&mut self, rd: u32, offset: usize) {
        self.0.push(0xb940_0000 | ((offset as u32 / 4) << 10) | rd);
    }

    fn store(&mut self, rs: u32, offset: usize) {
        self.0.push(0xb900_0000 | ((offset as u32 / 4) << 10) | rs);
    }

    fn imm(&mut self, rd: u32, value: u32) {
        self.0.push(0x5280_0000 | ((value & 0xffff) << 5) | rd); // movz
        if value >> 16 != 0 {
            self.0.push(0x72a0_0000 | ((value >> 16) << 5) | rd); // movk lsl 16
        }
    }

    fn input(&mut self, rd: u32, value: Input) {
        match value {
            Input::Reg(reg) => self.load(rd, reg_offset(reg)),
            Input::Imm(value) => self.imm(rd, value),
            Input::Ram(_) => self.0.push(0x2a01_03e0 | rd), // mov wd,w1
        }
    }

    fn flag(&mut self, bit: u32) {
        // bfi w5,w6,#bit,#1
        self.0.push(0x3300_00c5 | (((32 - bit) % 32) << 16));
    }

    fn condition_flag(&mut self, bit: u32, condition: u32) {
        self.0.push(0x1a9f_07e6 | ((condition ^ 1) << 12)); // cset w6,cond
        self.flag(bit);
    }

    fn binary(&mut self, op: Alu, a: Input, b: Input) {
        self.input(2, a);
        self.input(3, b);
        self.0.push(match op {
            Alu::Add => 0x2b03_0044,             // adds w4,w2,w3
            Alu::Sub | Alu::Cmp => 0x6b03_0044,  // subs
            Alu::And | Alu::Test => 0x6a03_0044, // ands
            Alu::Or => 0x2a03_0044,              // orr
            Alu::Xor => 0x4a03_0044,             // eor
        });
        if matches!(op, Alu::Or | Alu::Xor) {
            self.0.push(0x6a04_009f); // tst w4,w4
        }
        if !matches!(op, Alu::Cmp | Alu::Test) {
            let Input::Reg(dst) = a else { unreachable!() };
            self.store(4, reg_offset(dst));
        }
        self.load(5, FLAGS);
        // ARM C means no borrow after SUB. ANDS/TST clear C and V.
        self.condition_flag(
            0,
            if matches!(op, Alu::Sub | Alu::Cmp) {
                3
            } else {
                2
            },
        );
        self.condition_flag(11, 6); // V
        if matches!(op, Alu::Add | Alu::Sub | Alu::Cmp) {
            // AF = (a ^ b ^ result) & 16. Preserve AF on logical ops.
            self.0.extend([0x4a03_0046, 0x4a04_00c6, 0x5304_7cc6]);
            self.flag(4);
        }
        self.szp();
    }

    fn shr(&mut self, dst: usize, n: u8) {
        self.load(2, reg_offset(dst));
        self.0.push(0x5300_7c44 | (u32::from(n) << 16)); // lsr w4,w2,n
        self.store(4, reg_offset(dst));
        self.load(5, FLAGS);
        self.0.push(0x5300_7c46 | (u32::from(n - 1) << 16));
        self.flag(0);
        if n == 1 {
            self.0.push(0x531f_7c46); // original sign -> OF
            self.flag(11);
        }
        self.0.push(0x6a04_009f); // tst w4,w4
        self.szp();
    }

    fn szp(&mut self) {
        self.condition_flag(6, 0); // Z
        self.condition_flag(7, 4); // N
        // Even parity of the low byte, folded right by 4, 2 and 1.
        self.0
            .extend([0x4a44_1086, 0x4a46_08c6, 0x4a46_04c6, 0x2a26_03e6]);
        self.flag(2);
        self.store(5, FLAGS);
    }

    fn branch(&mut self, cc: Option<u8>, fallthrough: u32, target: u32) {
        if let Some(cc) = cc {
            self.load(5, FLAGS);
            let mask = match cc >> 1 {
                0 => OF,
                1 => CF,
                2 => ZF,
                3 => CF | ZF,
                4 => SF,
                5 => PF,
                _ => {
                    // For signed conditions replace scratch SF with SF xor OF.
                    self.0.extend([0x4a45_10a6, 0x5307_7cc6]);
                    self.flag(7);
                    if cc >> 1 == 7 { SF | ZF } else { SF }
                }
            };
            self.imm(6, mask);
            self.0.push(0x6a06_00bf); // tst w5,w6
            self.imm(2, fallthrough);
            self.imm(3, target);
            // csel w2,w3,w2,ne (even x86 conditions) or eq (odd)
            self.0.push(0x1a82_0062 | (u32::from(cc & 1 == 0) << 12));
        } else {
            self.imm(2, target);
        }
        self.store(2, EIP);
    }

    fn mmx(&mut self, op: Mmx) {
        // MMX aliases the physical x87 significands, independently of TOP.
        let st = |reg: usize| {
            assert!(reg < 8);
            offset_of!(Cpu, st) + reg * size_of::<Ext80>()
        };
        let sig = |reg| st(reg) + offset_of!(Ext80, significand);
        let load = |dst: u32, src: Input| match src {
            Input::Reg(reg) => 0xfd40_0000 | ((sig(reg) as u32 / 8) << 10) | dst, // ldr dN
            Input::Ram(_) => 0x9e67_0020 | dst,                                   // fmov dN,x1
            _ => unreachable!(),
        };
        let dst = match op {
            Mmx::Movq(dst, src) => {
                self.0.push(load(0, src));
                dst
            }
            Mmx::Paddw(dst, src) => {
                self.0.push(load(0, Input::Reg(dst)));
                self.0.push(load(1, src));
                self.0.push(0x0e61_8400); // add v0.4h,v0.4h,v1.4h
                dst
            }
            Mmx::Psraw(dst, n) => {
                self.0.push(load(0, Input::Reg(dst)));
                if n != 0 {
                    self.0.push(0x0f00_0400 | ((32 - u32::from(n)) << 16)); // sshr v0.4h
                }
                dst
            }
            Mmx::Packuswb(dst, src) => {
                self.0.push(load(0, Input::Reg(dst)));
                self.0.push(load(1, Input::Reg(src)));
                // Clamp before narrowing to leave the host FPSR.QC unchanged.
                self.0.extend([
                    0x6e18_0420, // ins v0.d[1],v1.d[0]
                    0x4f07_87e2, // movi v2.8h,255
                    0x4f00_8403, // movi v3.8h,0
                    0x4e63_6400, // smax v0.8h,v0.8h,v3.8h
                    0x4e62_6c00, // smin v0.8h,v0.8h,v2.8h
                    0x0e21_2800, // xtn v0.8b,v0.8h
                ]);
                dst
            }
            Mmx::Pextrw(dst, src, lane) => {
                let index = sig(src) as u32 / 2 + u32::from(lane);
                self.0.push(0x7940_0002 | (index << 10)); // ldrh w2
                self.store(2, reg_offset(dst));
                return;
            }
        };
        let exponent = st(dst) + offset_of!(Ext80, sign_exponent);
        self.0.push(0xfd00_0000 | ((sig(dst) as u32 / 8) << 10)); // str d0
        self.0.push(0x1280_0002); // movn w2,0
        self.0.push(0x7900_0002 | ((exponent as u32 / 2) << 10)); // strh w2
    }

    fn pop(&mut self, stack: usize, destination: usize) {
        self.load(2, reg_offset(stack));
        self.0.push(0x1100_1042); // add w2,w2,4
        self.store(2, reg_offset(ESP));
        self.store(1, destination);
    }
}

pub(super) fn compile(pc: u32, bytes: &[u8; WINDOW], limit: u32) -> Option<(Block, Vec<u32>)> {
    let mut decoder = Decoder(bytes);
    let mut emit = Emitter(vec![0xd503_245f]); // bti c (hint on older CPUs)
    let mut block = Block {
        count: 0,
        span: 0,
        read: None,
        wide: false,
        mmx: false,
    };
    let mut terminated = false;
    while block.count < limit.min(4) {
        let Some(op) = decoder.instruction() else {
            break;
        };
        if let Some(read) = op.read() {
            if block.count != 0 {
                break;
            }
            block.read = Some(read);
            block.wide = matches!(op, Op::Mmx(_));
        }
        block.span = (WINDOW - decoder.0.len()) as u32;
        block.count += 1;
        match op {
            Op::Mov(dst, value) => {
                emit.input(2, value);
                emit.store(2, reg_offset(dst));
            }
            Op::Binary(op, a, b) => emit.binary(op, a, b),
            Op::Shr(dst, n) => emit.shr(dst, n),
            Op::Mmx(op) => {
                block.mmx = true;
                emit.mmx(op);
            }
            Op::Pop(dst) => emit.pop(ESP, reg_offset(dst)),
            Op::Leave => emit.pop(EBP, reg_offset(EBP)),
            Op::Ret => {
                emit.pop(ESP, EIP);
                terminated = true;
                break;
            }
            Op::Branch(cc, displacement) => {
                let next = pc.wrapping_add(block.span);
                emit.branch(cc, next, next.wrapping_add(displacement));
                terminated = true;
                break;
            }
        }
    }
    if block.count == 0 {
        return None;
    }
    if !terminated {
        emit.imm(2, pc.wrapping_add(block.span));
        emit.store(2, EIP);
    }
    emit.0.push(0xd65f_03c0); // ret
    Some((block, emit.0))
}
