//! Decoding of DS guest code (ARM and Thumb) into the instruction shapes both translators (host
//! A32 in `compile`, host A64 in `compile_a64`) work from. A Thumb opcode that has an ARM
//! equivalent is decoded as that ARM word, so a translator only knows the ARM forms.

// On a host that cannot run translated code only the tests use this.
#![cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]

/// The condition "always", as ARM numbers conditions (0 EQ ... 13 LE, 14 AL).
pub(super) const AL: u32 = 14;

/// The condition in the top four bits of an ARM word, if it is one (15 is not).
pub(super) fn condition(n: u32) -> Option<u32> {
    (n < 15).then_some(n)
}

/// Where the block's helper functions are (the host fills them in).
#[derive(Clone, Copy, Default)]
pub struct Helpers {
    /// The chain code every exit that knows where the guest goes next jumps to (with the key in
    /// r0 and the cycles spent so far in r11), or 0 when blocks return to Rust at each exit.
    pub stub: usize,
    pub ld8: usize,
    pub ld8s: usize,
    /// Indexed by `arm9 as usize`: the ARM7 rotates an odd halfword, the ARM9 does not.
    pub ld16: [usize; 2],
    pub ld16s: [usize; 2],
    pub ld32: usize,
    pub st8: usize,
    pub st16: usize,
    pub st32: usize,
    /// Runs one instruction in the interpreter: (cpu, bus, opcode, address | thumb) -> cycles.
    pub interp: usize,
    /// Runs a plain LDM or STM (no user bank, no pc) outside RAM: (cpu, bus, opcode, address) -> cycles.
    pub block: usize,
    /// Runs an MRS or MSR (ARM): (cpu, bus, opcode, address) -> cycles.
    pub psr: usize,
    /// The ARM9's page tables for loads and stores (`Hardware::build_fast_pages`), or 0.
    pub read_pages: usize,
    pub write_pages: usize,
    /// Whether a jump back a little (a loop) goes on through the chain code, instead of returning
    /// to the scheduler to be looked at as a possible idle loop: for blocks of a loop that is known
    /// to change something every trip.
    pub chain_loops: bool,
}

/// What `translate` made of the guest code at an address.
pub struct Translation {
    /// Host instructions, the block's code including its entry and exits.
    pub words: Vec<u32>,
    /// Guest bytes the block covers (what it must still find in RAM to be run).
    pub bytes: usize,
    pub instructions: u32,
    /// Whether the block may write memory (a store, a block transfer out, or an instruction left
    /// to the interpreter, which could be anything).
    pub stores: bool,
    /// The most cycles a run of the block can add up to (the tests check the accounting with it).
    #[cfg_attr(not(test), allow(dead_code))]
    pub max_cycles: u32,
}

/// A memory offset: an immediate, or a register shifted by an immediate.
#[derive(Clone, Copy)]
pub(super) enum Offset {
    Imm(u32),
    /// The ARM word's bits 11-4 (shift type and amount; bit 4 clear) and Rm.
    Reg { rm: u32, shift: u32 },
}

#[derive(Clone, Copy)]
pub(super) struct Mem {
    pub(super) load: bool,
    /// 1, 2 or 4 bytes.
    pub(super) size: u32,
    pub(super) signed: bool,
    pub(super) rd: u32,
    pub(super) rn: u32,
    pub(super) offset: Offset,
    pub(super) pre: bool,
    pub(super) up: bool,
    pub(super) writeback: bool,
}

/// A block transfer without the S bit: LDM, STM, PUSH and POP.
#[derive(Clone, Copy)]
pub(super) struct Transfer {
    pub(super) load: bool,
    pub(super) rn: u32,
    pub(super) list: u32,
    pub(super) pre: bool,
    pub(super) up: bool,
    pub(super) writeback: bool,
    pub(super) opcode: u32,
}

/// One decoded guest instruction, in terms the emitter can handle.
pub(super) enum Insn {
    /// An ARM data-processing word (its condition bits are not used).
    Dp(u32),
    Mem(Mem),
    Transfer(Transfer),
    /// B or BL: the target, and the link address for BL.
    Branch { target: u32, link: Option<u32> },
    /// BX (and BLX register): the register, and the link address.
    BranchReg { rm: u32, link: Option<u32> },
    /// BLX to a constant address: bit 0 of `target` picks the instruction set it enters.
    BranchExchange { target: u32, link: u32 },
    /// Left to the interpreter, which runs exactly this instruction; `ends` when it may leave the
    /// block's straight line (a jump, or a change the block's later instructions would not see).
    Interp { opcode: u32, ends: bool },
}

pub(super) struct Decoded {
    pub(super) insn: Insn,
    pub(super) cond: u32,
    /// The value r15 reads in this instruction (and `pc_align` for Thumb's literal loads).
    pub(super) pc_read: u32,
    /// How many guest bytes it takes (a Thumb BL is two halfwords).
    pub(super) size: u32,
    /// The guest opcode as it is in memory (a Thumb halfword stays one), for handing the
    /// instruction to the interpreter.
    pub(super) opcode: u32,
}

pub(super) fn decode_arm(op: u32, address: u32, arm9: bool) -> Option<Decoded> {
    let pc_read = address.wrapping_add(8);
    if op >> 25 == 0x7d && arm9 {
        // BLX to Thumb: the H bit is the target's halfword.
        let offset = ((op << 8) as i32 >> 6) as u32 | (op >> 23 & 2);
        let insn = Insn::BranchExchange {
            target: pc_read.wrapping_add(offset) | 1,
            link: address.wrapping_add(4),
        };
        return Some(Decoded { insn, cond: AL, pc_read, size: 4, opcode: op });
    }
    let cond = condition(op >> 28)?;
    let interp = |ends| Insn::Interp { opcode: op, ends };
    let insn = if op & 0x0ff0_00f0 == 0x0120_0070 {
        return None; // BKPT traps
    } else if op & 0x0fff_fff0 == 0x012f_ff30 {
        // BLX register is the ARM9's.
        arm9.then_some(())?;
        Insn::BranchReg { rm: op & 15, link: Some(address.wrapping_add(4)) }
    } else if op & 0x0fff_0ff0 == 0x016f_0f10 || op & 0x0f90_0ff0 == 0x0100_0050 || op & 0x0f90_0090 == 0x0100_0080 {
        // CLZ, saturating arithmetic and the DSP multiplies: ARM9 only (the ARM7 traps on them).
        if !arm9 {
            return None;
        }
        interp(false)
    } else {
        match op >> 25 & 7 {
            0 if op & 0x0fff_fff0 == 0x012f_ff10 => Insn::BranchReg { rm: op & 15, link: None },
            0 if op & 0x90 == 0x90 => match arm_halfword(op, arm9) {
                Some(m) => Insn::Mem(m),
                // Multiplies and swaps run in the interpreter; the rest of this space is its own.
                None if op >> 5 & 3 == 0 && !matches!((op >> 23 & 3, op & 1 << 22 != 0), (0, true)) => {
                    if op >> 23 & 3 == 2 && op & 0x0030_0f00 != 0 {
                        return None;
                    }
                    interp(false)
                }
                None => return None,
            },
            // MRS and MSR (MSR can switch modes, but a block keeps nothing of the registers).
            0 | 1 if op >> 23 & 3 == 2 && op & 1 << 20 == 0 => match (op >> 21 & 1, op >> 25 & 1) {
                (0, 0) if op & 0xfff == 0 => interp(false),
                (1, _) => interp(false),
                _ => return None,
            },
            // A write to r15 that restores the CPSR or runs on a condition (an exception return).
            0 | 1 if op >> 12 & 15 == 15
                && !(8..12).contains(&(op >> 21 & 15))
                && (op & 1 << 20 != 0 || cond != AL) =>
            {
                interp(true)
            }
            0 | 1 => Insn::Dp(op),
            3 if op & 0x10 != 0 => return None,
            2 | 3 => match arm_single(op) {
                Some(m) => Insn::Mem(m),
                // A load of r15 jumps (and, on the ARM9, can change the instruction set).
                None if op & 1 << 20 != 0 && op >> 12 & 15 == 15 && (op >> 16 & 15 != 15) => interp(true),
                None => return None,
            },
            // LDM and STM. With the S bit they touch the user bank or restore the CPSR.
            4 if op & 1 << 22 == 0 => Insn::Transfer(Transfer {
                load: op & 1 << 20 != 0,
                rn: op >> 16 & 15,
                list: op & 0xffff,
                pre: op & 1 << 24 != 0,
                up: op & 1 << 23 != 0,
                writeback: op & 1 << 21 != 0,
                opcode: op,
            }),
            4 => interp(op & 1 << 20 != 0 && op & 1 << 15 != 0),
            5 => {
                let offset = ((op << 8) as i32 >> 6) as u32;
                Insn::Branch {
                    target: pc_read.wrapping_add(offset),
                    link: (op & 1 << 24 != 0).then_some(address.wrapping_add(4)),
                }
            }
            // Coprocessor 15 (the caches and TCMs): the block ends so the bus sees the change.
            7 if op & 0x0100_0010 == 0x10 => interp(true),
            _ => return None,
        }
    };
    Some(Decoded { insn, cond, pc_read, size: 4, opcode: op })
}

pub(super) fn arm_single(op: u32) -> Option<Mem> {
    let (rn, rd) = (op >> 16 & 15, op >> 12 & 15);
    let writeback = op & 1 << 24 == 0 || op & 1 << 21 != 0;
    if rd == 15 || (rn == 15 && writeback) {
        return None;
    }
    let offset = if op & 1 << 25 == 0 {
        Offset::Imm(op & 0xfff)
    } else {
        Offset::Reg { rm: op & 15, shift: op & 0xff0 }
    };
    Some(Mem {
        load: op & 1 << 20 != 0,
        size: if op & 1 << 22 != 0 { 1 } else { 4 },
        signed: false,
        rd,
        rn,
        offset,
        pre: op & 1 << 24 != 0,
        up: op & 1 << 23 != 0,
        writeback,
    })
}

pub(super) fn arm_halfword(op: u32, arm9: bool) -> Option<Mem> {
    let (rn, rd) = (op >> 16 & 15, op >> 12 & 15);
    let (load, s, h) = (op & 1 << 20 != 0, op >> 6 & 1, op >> 5 & 1);
    let writeback = op & 1 << 24 == 0 || op & 1 << 21 != 0;
    // Halfword stores, loads, and signed loads; LDRD/STRD (ARM9) are left out.
    let (size, signed) = match (load, s, h) {
        (_, 0, 1) => (2, false),
        (true, 1, 0) => (1, true),
        (true, 1, 1) => (2, true),
        _ => return None,
    };
    let _ = arm9;
    if rd == 15 || (rn == 15 && writeback) {
        return None;
    }
    let offset = if op & 1 << 22 != 0 {
        Offset::Imm(op >> 4 & 0xf0 | op & 0xf)
    } else if op & 0xf00 == 0 {
        Offset::Reg { rm: op & 15, shift: 0 }
    } else {
        return None;
    };
    Some(Mem { load, size, signed, rd, rn, offset, pre: op & 1 << 24 != 0, up: op & 1 << 23 != 0, writeback })
}

/// A Thumb opcode (and the halfword after it, for BL) as the ARM word it
/// stands for, with every Thumb data-processing form setting the flags as
/// Thumb does.
pub(super) fn decode_thumb(h: u32, next: Option<u32>, address: u32, arm9: bool) -> Option<Decoded> {
    let pc_read = address.wrapping_add(4);
    let al = AL;
    let done = |insn, size| Some(Decoded { insn, cond: al, pc_read, size, opcode: h });
    let lo = |n: u32| h >> n & 7;
    let (rd, rs) = (h & 7, h >> 3 & 7);
    match h >> 8 {
        0x00..=0x17 => {
            // LSL/LSR/ASR rd, rs, #imm5 -> MOVS rd, rs, <shift> #imm5
            let word = 0xe1b0_0000 | rd << 12 | (h >> 6 & 31) << 7 | (h >> 11) << 5 | rs;
            done(Insn::Dp(word), 2)
        }
        0x18..=0x1f => {
            // ADDS/SUBS rd, rs, rn|#imm3
            let op = if h & 1 << 9 != 0 { 0x0050_0000 } else { 0x0090_0000 };
            let third = if h & 1 << 10 != 0 { 1 << 25 | lo(6) } else { lo(6) };
            done(Insn::Dp(0xe000_0000 | op | rs << 16 | rd << 12 | third), 2)
        }
        0x20..=0x3f => {
            let rd = h >> 8 & 7;
            let imm = h & 0xff;
            let word = match h >> 11 & 3 {
                0 => 0xe3b0_0000 | rd << 12 | imm,
                1 => 0xe350_0000 | rd << 16 | imm,
                2 => 0xe290_0000 | rd << 16 | rd << 12 | imm,
                _ => 0xe250_0000 | rd << 16 | rd << 12 | imm,
            };
            done(Insn::Dp(word), 2)
        }
        0x40..=0x43 => {
            let shift_reg = |kind: u32| 0xe1b0_0010 | rd << 12 | rs << 8 | kind << 5 | rd;
            let word = match h >> 6 & 15 {
                0x0 => 0xe010_0000 | rd << 16 | rd << 12 | rs,
                0x1 => 0xe030_0000 | rd << 16 | rd << 12 | rs,
                0x2 => shift_reg(0),
                0x3 => shift_reg(1),
                0x4 => shift_reg(2),
                0x5 => 0xe0b0_0000 | rd << 16 | rd << 12 | rs,
                0x6 => 0xe0d0_0000 | rd << 16 | rd << 12 | rs,
                0x7 => shift_reg(3),
                0x8 => 0xe110_0000 | rd << 16 | rs,
                0x9 => 0xe270_0000 | rs << 16 | rd << 12,
                0xa => 0xe150_0000 | rd << 16 | rs,
                0xb => 0xe170_0000 | rd << 16 | rs,
                0xc => 0xe190_0000 | rd << 16 | rd << 12 | rs,
                0xe => 0xe1d0_0000 | rd << 16 | rd << 12 | rs,
                0xf => 0xe1f0_0000 | rd << 12 | rs,
                _ => return done(Insn::Interp { opcode: h, ends: false }, 2), // MUL: cycles depend on the multiplier
            };
            done(Insn::Dp(word), 2)
        }
        0x44..=0x47 => {
            let rd = h & 7 | h >> 4 & 8;
            let rm = h >> 3 & 15;
            match h >> 8 & 3 {
                0 => done(Insn::Dp(0xe080_0000 | rd << 16 | rd << 12 | rm), 2),
                1 => done(Insn::Dp(0xe150_0000 | rd << 16 | rm), 2),
                2 => done(Insn::Dp(0xe1a0_0000 | rd << 12 | rm), 2),
                _ if h & 0x80 != 0 => {
                    // BLX register is the ARM9's.
                    arm9.then_some(())?;
                    done(Insn::BranchReg { rm, link: Some(address.wrapping_add(2) | 1) }, 2)
                }
                _ => done(Insn::BranchReg { rm, link: None }, 2),
            }
        }
        0x48..=0x4f => {
            // LDR rd, [pc, #imm8 * 4]: the address is a constant.
            let base = address.wrapping_add(4) & !3;
            let mem = Mem {
                load: true,
                size: 4,
                signed: false,
                rd: h >> 8 & 7,
                rn: 15,
                offset: Offset::Imm((h & 0xff) << 2),
                pre: true,
                up: true,
                writeback: false,
            };
            Some(Decoded { insn: Insn::Mem(mem), cond: al, pc_read: base, size: 2, opcode: h })
        }
        0x50..=0x5f => {
            let (load, size, signed) = match h >> 9 & 7 {
                0 => (false, 4, false),
                1 => (false, 2, false),
                2 => (false, 1, false),
                3 => (true, 1, true),
                4 => (true, 4, false),
                5 => (true, 2, false),
                6 => (true, 1, false),
                _ => (true, 2, true),
            };
            let offset = Offset::Reg { rm: h >> 6 & 7, shift: 0 };
            done(Insn::Mem(Mem { load, size, signed, rd, rn: rs, offset, pre: true, up: true, writeback: false }), 2)
        }
        0x60..=0x8f => {
            let imm = h >> 6 & 31;
            let (size, load) = match h >> 11 {
                12 => (4, false),
                13 => (4, true),
                14 => (1, false),
                15 => (1, true),
                16 => (2, false),
                _ => (2, true),
            };
            let offset = Offset::Imm(imm * size);
            done(Insn::Mem(Mem { load, size, signed: false, rd, rn: rs, offset, pre: true, up: true, writeback: false }), 2)
        }
        0x90..=0x9f => {
            let offset = Offset::Imm((h & 0xff) << 2);
            let mem = Mem { load: h & 1 << 11 != 0, size: 4, signed: false, rd: h >> 8 & 7, rn: 13, offset, pre: true, up: true, writeback: false };
            done(Insn::Mem(mem), 2)
        }
        0xa0..=0xaf => {
            // ADD rd, pc|sp, #imm8 * 4 (no flags).
            let rd = h >> 8 & 7;
            let imm = (h & 0xff) << 2;
            let encoded = super::arm::encode_imm(imm)?;
            let (rn, pc_read) = if h & 1 << 11 != 0 { (13, pc_read) } else { (15, address.wrapping_add(4) & !3) };
            let word = 0xe280_0000 | rn << 16 | rd << 12 | encoded;
            Some(Decoded { insn: Insn::Dp(word), cond: al, pc_read, size: 2, opcode: h })
        }
        0xb4 | 0xb5 => {
            let list = h & 0xff | (h & 0x100) << 6;
            let push = Transfer { load: false, rn: 13, list, pre: true, up: false, writeback: true, opcode: h };
            done(Insn::Transfer(push), 2)
        }
        0xbc | 0xbd => {
            let list = h & 0xff | (h & 0x100) << 7;
            let pop = Transfer { load: true, rn: 13, list, pre: false, up: true, writeback: true, opcode: h };
            done(Insn::Transfer(pop), 2)
        }
        0xc0..=0xcf => {
            let multiple = Transfer {
                load: h & 1 << 11 != 0,
                rn: h >> 8 & 7,
                list: h & 0xff,
                pre: false,
                up: true,
                writeback: true,
                opcode: h,
            };
            done(Insn::Transfer(multiple), 2)
        }
        0xb0 => {
            let encoded = super::arm::encode_imm((h & 0x7f) << 2)?;
            let op = if h & 0x80 != 0 { 0xe240_0000 } else { 0xe280_0000 };
            done(Insn::Dp(op | 13 << 16 | 13 << 12 | encoded), 2)
        }
        0xd0..=0xdd => {
            let cond = condition(h >> 8 & 15)?;
            let offset = (h as u8 as i8 as i32 as u32) << 1;
            Some(Decoded { insn: Insn::Branch { target: pc_read.wrapping_add(offset), link: None }, cond, pc_read, size: 2, opcode: h })
        }
        0xe0..=0xe7 => {
            let offset = ((h << 21) as i32 >> 20) as u32;
            done(Insn::Branch { target: pc_read.wrapping_add(offset), link: None }, 2)
        }
        0xf0..=0xf7 => {
            // BL in two halves; the second must be a plain BL's.
            let second = next?;
            let high = ((h << 21) as i32 >> 9) as u32;
            let target = pc_read.wrapping_add(high).wrapping_add((second & 0x7ff) << 1);
            let link = address.wrapping_add(4) | 1;
            match second >> 11 {
                0x1f => done(Insn::Branch { target, link: Some(link) }, 4),
                // BLX to ARM is the ARM9's; the target is word aligned.
                0x1d if arm9 => done(Insn::BranchExchange { target: target & !3, link }, 4),
                _ => None,
            }
        }
        _ => None,
    }
}

pub(super) fn halfword(source: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(source.get(at..at + 2)?.try_into().ok()?)))
}

pub(super) fn word(source: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(source.get(at..at + 4)?.try_into().ok()?))
}
