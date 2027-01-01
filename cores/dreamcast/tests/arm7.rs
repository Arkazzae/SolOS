//! The ARM7DI on a flat memory: data processing and its flags and shifts, multiplies, the load and store forms,
//! block transfers, branches, the modes with their banked registers, and the exceptions.

use dreamcast::arm7::{Arm7, ArmBus, C, F, FIQ, I, IRQ, N, SVC, SYSTEM, UNDEFINED, USER, V, Z};

struct Mem(Vec<u8>);

impl Mem {
    fn new() -> Mem {
        Mem(vec![0; 0x2000])
    }

    fn load(&mut self, at: u32, code: &[u32]) {
        for (i, w) in code.iter().enumerate() {
            self.write32(at + 4 * i as u32, *w);
        }
    }
}

impl ArmBus for Mem {
    fn read8(&mut self, a: u32) -> u8 {
        self.0[a as usize]
    }
    fn read16(&mut self, a: u32) -> u16 {
        u16::from_le_bytes([self.0[a as usize], self.0[a as usize + 1]])
    }
    fn read32(&mut self, a: u32) -> u32 {
        u32::from_le_bytes(self.0[a as usize..a as usize + 4].try_into().unwrap())
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.0[a as usize] = v;
    }
    fn write16(&mut self, a: u32, v: u16) {
        self.0[a as usize..a as usize + 2].copy_from_slice(&v.to_le_bytes());
    }
    fn write32(&mut self, a: u32, v: u32) {
        self.0[a as usize..a as usize + 4].copy_from_slice(&v.to_le_bytes());
    }
}

// Encoders: condition AL unless said.
const AL: u32 = 0xE000_0000;
const EOR: u32 = 1;
const SUB: u32 = 2;
const RSB: u32 = 3;
const ADD: u32 = 4;
const ADC: u32 = 5;
const SBC: u32 = 6;
const CMP: u32 = 10;
const ORR: u32 = 12;
const MOV: u32 = 13;
const MVN: u32 = 15;

fn dp(op: u32, s: bool, rn: u32, rd: u32, operand2: u32) -> u32 {
    AL | op << 21 | (s as u32) << 20 | rn << 16 | rd << 12 | operand2
}

/// An immediate operand: an 8-bit value rotated right by 2 * rot.
fn imm(value: u32, rot: u32) -> u32 {
    1 << 25 | rot << 8 | value
}

/// A register operand with an immediate shift (kind 0 LSL, 1 LSR, 2 ASR, 3 ROR).
fn reg(rm: u32, kind: u32, amount: u32) -> u32 {
    amount << 7 | kind << 5 | rm
}

fn run(code: &[u32], steps: usize) -> (Arm7, Mem) {
    let mut mem = Mem::new();
    mem.load(0, code);
    let mut cpu = Arm7::new();
    // Start in system mode with interrupts open, as a program does after its set-up.
    cpu.cpsr = SYSTEM;
    for _ in 0..steps {
        cpu.step(&mut mem);
    }
    (cpu, mem)
}

#[test]
fn reset_state_is_supervisor_mode_with_interrupts_off() {
    let cpu = Arm7::new();
    assert_eq!((cpu.mode(), cpu.cpsr & (I | F), cpu.r[15]), (SVC, I | F, 0));
}

#[test]
fn arithmetic_sets_the_flags_the_chip_does() {
    // r0 = 0x80000000; ADDS r1, r0, r0 -> 0 with carry, zero and overflow.
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(2, 1)), dp(ADD, true, 0, 1, reg(0, 0, 0))], 2);
    assert_eq!((cpu.r[0], cpu.r[1]), (0x8000_0000, 0));
    assert_eq!(cpu.cpsr & (N | Z | C | V), Z | C | V);
    // SUBS: 5 - 7 borrows (carry clear) and is negative.
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(5, 0)), dp(SUB, true, 0, 1, imm(7, 0))], 2);
    assert_eq!((cpu.r[1], cpu.cpsr & (N | Z | C | V)), (0xFFFF_FFFE, N));
    // CMP sets flags only; equal operands set Z and C.
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(9, 0)), dp(CMP, true, 0, 0, imm(9, 0))], 2);
    assert_eq!((cpu.r[0], cpu.cpsr & (N | Z | C | V)), (9, Z | C));
    // ADC and SBC use the carry: 0xFFFFFFFF + 1 carries into the next add.
    let (cpu, _) = run(
        &[dp(MVN, false, 0, 0, imm(0, 0)), dp(ADD, true, 0, 1, imm(1, 0)), dp(ADC, false, 1, 2, imm(10, 0)), dp(SBC, false, 2, 3, imm(1, 0))],
        4,
    );
    assert_eq!((cpu.r[1], cpu.r[2], cpu.r[3]), (0, 11, 10));
    // RSB: 3 - r0.
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(1, 0)), dp(RSB, false, 0, 1, imm(3, 0))], 2);
    assert_eq!(cpu.r[1], 2);
}

#[test]
fn shifts_and_their_carry_out() {
    // MOVS r1, r0 LSR #1 with r0 = 3 leaves 1 and the carry set.
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(3, 0)), dp(MOV, true, 0, 1, reg(0, 1, 1))], 2);
    assert_eq!((cpu.r[1], cpu.cpsr & C), (1, C));
    // LSR #0 in the immediate form means 32: zero, with the sign bit as carry.
    let (cpu, _) = run(&[dp(MVN, false, 0, 0, imm(0, 0)), dp(MOV, true, 0, 1, reg(0, 1, 0))], 2);
    assert_eq!((cpu.r[1], cpu.cpsr & (C | Z)), (0, C | Z));
    // ASR #0 means 32 too: all sign bits.
    let (cpu, _) = run(&[dp(MVN, false, 0, 0, imm(0, 0)), dp(MOV, false, 0, 1, reg(0, 2, 0))], 2);
    assert_eq!(cpu.r[1], 0xFFFF_FFFF);
    // ROR #0 is RRX: the carry comes in at the top.
    let (cpu, _) = run(
        &[dp(MOV, false, 0, 0, imm(2, 0)), dp(CMP, true, 0, 0, imm(2, 0)), dp(MOV, false, 0, 1, reg(0, 3, 0))],
        3,
    );
    assert_eq!(cpu.r[1], 0x8000_0001);
    // A register-specified shift: LSL by r2 = 4.
    let (cpu, _) = run(
        &[dp(MOV, false, 0, 0, imm(1, 0)), dp(MOV, false, 0, 2, imm(4, 0)), dp(MOV, false, 0, 1, 2 << 8 | 0x10)],
        3,
    );
    assert_eq!(cpu.r[1], 16);
    // A rotated immediate gives its top bit as the carry out of a logical operation.
    let (cpu, _) = run(&[dp(MOV, true, 0, 1, imm(2, 1))], 1);
    assert_eq!((cpu.r[1], cpu.cpsr & (N | Z | C)), (0x8000_0000, N | C));
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(0xF0, 0)), dp(EOR, false, 0, 1, imm(0xFF, 0)), dp(ORR, false, 1, 2, imm(1, 12))], 3);
    assert_eq!((cpu.r[1], cpu.r[2]), (0x0F, 0x0F | 0x100));
}

#[test]
fn conditions_skip_instructions() {
    // CMP r0, #0 (Z set), then ADDNE does nothing and ADDEQ adds.
    let addne = (dp(ADD, false, 1, 1, imm(1, 0)) & 0x0FFF_FFFF) | 0x1000_0000;
    let addeq = dp(ADD, false, 1, 1, imm(1, 0)) & 0x0FFF_FFFF;
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(0, 0)), dp(CMP, true, 0, 0, imm(0, 0)), addne, addeq], 4);
    assert_eq!(cpu.r[1], 1);
}

#[test]
fn multiplies() {
    let mul = |s: u32, rd: u32, rs: u32, rm: u32| AL | s << 20 | rd << 16 | rs << 8 | 0x90 | rm;
    let (cpu, _) = run(
        &[dp(MOV, false, 0, 0, imm(7, 0)), dp(MOV, false, 0, 1, imm(6, 0)), mul(1, 2, 0, 1)],
        3,
    );
    assert_eq!((cpu.r[2], cpu.cpsr & (N | Z)), (42, 0));
    // MLA r3 = r0 * r1 + r2.
    let mla = AL | 1 << 21 | 3 << 16 | 2 << 12 | 1 << 8 | 0x90;
    let (cpu, _) = run(&[dp(MOV, false, 0, 0, imm(7, 0)), dp(MOV, false, 0, 1, imm(6, 0)), dp(MOV, false, 0, 2, imm(100, 0)), mla], 4);
    assert_eq!(cpu.r[3], 7 * 6 + 100);
    // UMULL and SMULL of 0xFFFFFFFF * 2.
    let long = |signed: u32| AL | 1 << 23 | signed << 22 | 5 << 16 | 4 << 12 | 1 << 8 | 0x90;
    let prog = |signed| [dp(MVN, false, 0, 0, imm(0, 0)), dp(MOV, false, 0, 1, imm(2, 0)), long(signed)];
    let (cpu, _) = run(&prog(0), 3);
    assert_eq!((cpu.r[5], cpu.r[4]), (1, 0xFFFF_FFFE));
    let (cpu, _) = run(&prog(1), 3);
    assert_eq!((cpu.r[5], cpu.r[4]), (0xFFFF_FFFF, 0xFFFF_FFFE));
}

#[test]
fn loads_and_stores_in_their_forms() {
    let ldr = |l: u32, b: u32, p: u32, u: u32, w: u32, rn: u32, rd: u32, off: u32| AL | 1 << 26 | p << 24 | u << 23 | b << 22 | w << 21 | l << 20 | rn << 16 | rd << 12 | off;
    let code = [
        dp(MOV, false, 0, 0, imm(0x40, 2)), // r0 = 0x40 ror 4 = 0x04000000? use a small address instead
        dp(MOV, false, 0, 0, imm(0x80, 0)), // r0 = 0x80
        dp(MVN, false, 0, 1, imm(0x55, 0)), // r1 = 0xFFFFFFAA
        ldr(0, 0, 1, 1, 0, 0, 1, 4),        // STR r1, [r0, #4]
        ldr(1, 0, 1, 1, 0, 0, 2, 4),        // LDR r2, [r0, #4]
        ldr(1, 1, 1, 1, 0, 0, 3, 5),        // LDRB r3, [r0, #5]
        ldr(1, 0, 1, 1, 0, 0, 4, 5),        // LDR r4, [r0, #5]: unaligned, rotated
        ldr(1, 0, 0, 1, 0, 0, 5, 8),        // LDR r5, [r0], #8: post-index
    ];
    let (cpu, mem) = run(&code, 8);
    assert_eq!(mem.0[0x84..0x88], 0xFFFF_FFAAu32.to_le_bytes());
    assert_eq!(cpu.r[2], 0xFFFF_FFAA);
    assert_eq!(cpu.r[3], 0xFF);
    assert_eq!(cpu.r[4], 0xFFFF_FFAAu32.rotate_right(8));
    assert_eq!(cpu.r[0], 0x88, "post-index writeback");
    // STRB, pre-index writeback, and a subtracted offset.
    let code = [
        dp(MOV, false, 0, 0, imm(0x90, 0)),
        dp(MOV, false, 0, 1, imm(0xAB, 0)),
        ldr(0, 1, 1, 0, 1, 0, 1, 2), // STRB r1, [r0, #-2]!
    ];
    let (cpu, mem) = run(&code, 3);
    assert_eq!((cpu.r[0], mem.0[0x8E]), (0x8E, 0xAB));
    // Register offset with a shift: LDR r2, [r0, r1, LSL #2].
    let code = [
        dp(MOV, false, 0, 0, imm(0x80, 0)),
        dp(MOV, false, 0, 1, imm(2, 0)),
        dp(MOV, false, 0, 3, imm(0x77, 0)),
        ldr(0, 0, 1, 1, 0, 0, 3, 0), // STR r3, [r0]
        AL | 3 << 25 | 1 << 24 | 1 << 23 | 1 << 20 | 2 << 12 | 1 << 7 | 1, // LDR r2, [r0, r1, LSL #1]: base + 4
    ];
    let mut mem = Mem::new();
    mem.load(0, &code);
    mem.write32(0x84, 0x1234);
    let mut cpu = Arm7::new();
    cpu.cpsr = SYSTEM;
    for _ in 0..5 {
        cpu.step(&mut mem);
    }
    assert_eq!(cpu.r[2], 0x1234);
}

#[test]
fn halfword_and_signed_transfers() {
    let half = |l: u32, s: u32, h: u32, rn: u32, rd: u32, off: u32| AL | 1 << 24 | 1 << 23 | 1 << 22 | l << 20 | rn << 16 | rd << 12 | (off >> 4) << 8 | 0x90 | s << 6 | h << 5 | (off & 15);
    let mut mem = Mem::new();
    mem.load(
        0,
        &[
            dp(MOV, false, 0, 0, imm(0x80, 0)),
            half(1, 0, 1, 0, 1, 0), // LDRH r1, [r0]
            half(1, 1, 0, 0, 2, 2), // LDRSB r2, [r0, #2]
            half(1, 1, 1, 0, 3, 2), // LDRSH r3, [r0, #2]
            dp(MOV, false, 0, 4, imm(0xFF, 0)),
            half(0, 0, 1, 0, 4, 8), // STRH r4, [r0, #8]
        ],
    );
    mem.write32(0x80, 0x8070_F1F2);
    let mut cpu = Arm7::new();
    cpu.cpsr = SYSTEM;
    for _ in 0..6 {
        cpu.step(&mut mem);
    }
    assert_eq!((cpu.r[1], cpu.r[2]), (0xF1F2, 0x70));
    assert_eq!(mem.read16(0x88), 0xFF);
    // LDRSH sign-extends from bit 15: 0x8070 is negative.
    assert_eq!(cpu.r[3] as i32, 0x8070u16 as i16 as i32);
}

#[test]
fn block_transfers_and_the_stack() {
    let stm = |p: u32, u: u32, w: u32, rn: u32, list: u32| AL | 1 << 27 | p << 24 | u << 23 | w << 21 | rn << 16 | list;
    let ldm = |p: u32, u: u32, w: u32, rn: u32, list: u32| stm(p, u, w, rn, list) | 1 << 20;
    let code = [
        dp(MOV, false, 0, 13, imm(0x80, 0)),
        dp(MOV, false, 0, 0, imm(10, 0)),
        dp(MOV, false, 0, 1, imm(20, 0)),
        dp(MOV, false, 0, 2, imm(30, 0)),
        stm(1, 0, 1, 13, 0b0111), // STMDB sp!, {r0-r2}
        dp(MOV, false, 0, 0, imm(0, 0)),
        dp(MOV, false, 0, 1, imm(0, 0)),
        dp(MOV, false, 0, 2, imm(0, 0)),
        ldm(0, 1, 1, 13, 0b0111), // LDMIA sp!, {r0-r2}
    ];
    let (cpu, mut mem) = run(&code, 9);
    assert_eq!(cpu.r[13], 0x80);
    assert_eq!((cpu.r[0], cpu.r[1], cpu.r[2]), (10, 20, 30));
    assert_eq!((mem.read32(0x74), mem.read32(0x78), mem.read32(0x7C)), (10, 20, 30));
}

#[test]
fn branches_and_calls() {
    // B over a MOV, BL to a subroutine that returns with MOV pc, lr.
    let b = |link: u32, words: i32| AL | 5 << 25 | link << 24 | (words as u32 & 0xFF_FFFF);
    let code = [
        dp(MOV, false, 0, 0, imm(1, 0)),
        b(0, 1),                          // B +1 word: skips the next
        dp(MOV, false, 0, 0, imm(99, 0)), // skipped
        b(1, 1),                          // BL to the routine two words on
        dp(MOV, false, 0, 2, imm(7, 0)),  // runs after the return
        dp(ADD, false, 0, 1, imm(5, 0)),  // the routine: r1 = r0 + 5
        dp(MOV, false, 0, 15, reg(14, 0, 0)),
    ];
    let (cpu, _) = run(&code, 6);
    assert_eq!((cpu.r[0], cpu.r[1], cpu.r[2]), (1, 6, 7));
}

#[test]
fn swi_enters_supervisor_mode_and_returns_with_the_flags_restored() {
    let mut mem = Mem::new();
    // The handler at 8: MOVS pc, lr.
    mem.write32(0x08, dp(MOV, true, 0, 15, reg(14, 0, 0)));
    mem.load(0x100, &[dp(MOV, false, 0, 0, imm(1, 0)), AL | 0x0F00_0000 | 5, dp(MOV, false, 0, 1, imm(2, 0))]);
    let mut cpu = Arm7::new();
    cpu.cpsr = SYSTEM;
    cpu.r[15] = 0x100;
    let before = cpu.cpsr;
    cpu.step(&mut mem);
    cpu.step(&mut mem); // the SWI
    assert_eq!((cpu.mode(), cpu.r[15], cpu.r[14]), (SVC, 8, 0x108));
    assert_ne!(cpu.cpsr & I, 0);
    cpu.step(&mut mem); // MOVS pc, lr
    assert_eq!((cpu.mode(), cpu.r[15], cpu.cpsr), (SYSTEM, 0x108, before));
    cpu.step(&mut mem);
    assert_eq!((cpu.r[0], cpu.r[1]), (1, 2));
}

#[test]
fn an_undefined_instruction_takes_the_undefined_vector() {
    let (cpu, _) = run(&[AL | 0x0600_0010], 1);
    assert_eq!((cpu.mode(), cpu.r[15], cpu.r[14]), (UNDEFINED, 4, 4));
}

#[test]
fn fiq_banks_r8_to_r14_and_returns_where_it_left() {
    let mut mem = Mem::new();
    mem.write32(0x1C, dp(SUB, true, 14, 15, imm(4, 0))); // SUBS pc, lr, #4
    mem.load(
        0,
        &[dp(MOV, false, 0, 8, imm(8, 0)), dp(MOV, false, 0, 13, imm(0x50, 0)), dp(MOV, false, 0, 9, imm(9, 0)), dp(ADD, false, 9, 10, imm(1, 0))],
    );
    let mut cpu = Arm7::new();
    cpu.cpsr = SYSTEM;
    cpu.step(&mut mem);
    cpu.step(&mut mem);
    cpu.fiq_line = true;
    cpu.step(&mut mem); // taken instead of the third instruction
    assert_eq!((cpu.mode(), cpu.r[15]), (FIQ, 0x1C));
    assert_eq!(cpu.r[14], 0x08 + 4, "return address + 4");
    assert_ne!(cpu.cpsr & (I | F), 0);
    cpu.r[8] = 0xDEAD; // FIQ's own r8
    cpu.fiq_line = false;
    cpu.step(&mut mem); // SUBS pc, lr, #4
    assert_eq!((cpu.mode(), cpu.r[15], cpu.r[8], cpu.r[13]), (SYSTEM, 8, 8, 0x50));
    cpu.step(&mut mem);
    cpu.step(&mut mem);
    assert_eq!(cpu.r[10], 10);
}

#[test]
fn irq_is_masked_by_the_i_bit_and_swp_swaps() {
    let mut mem = Mem::new();
    mem.load(0, &[dp(MOV, false, 0, 0, imm(1, 0)), dp(MOV, false, 0, 0, imm(2, 0))]);
    let mut cpu = Arm7::new();
    cpu.cpsr = SYSTEM | I;
    cpu.irq_line = true;
    cpu.step(&mut mem);
    assert_eq!((cpu.mode(), cpu.r[0]), (SYSTEM, 1), "masked");
    cpu.cpsr &= !I;
    cpu.step(&mut mem);
    assert_eq!((cpu.mode(), cpu.r[15], cpu.r[14]), (IRQ, 0x18, 4 + 4), "the next instruction + 4");
    // SWP r1, r2, [r3]
    let mut mem = Mem::new();
    mem.load(0, &[AL | 0x0100_0090 | 3 << 16 | 1 << 12 | 2]);
    mem.write32(0x100, 0xAAAA);
    let mut cpu = Arm7::new();
    cpu.cpsr = SYSTEM;
    cpu.r[2] = 0xBBBB;
    cpu.r[3] = 0x100;
    cpu.step(&mut mem);
    assert_eq!((cpu.r[1], mem.read32(0x100)), (0xAAAA, 0xBBBB));
}

#[test]
fn msr_and_mrs_move_the_status_and_switch_modes() {
    // MSR cpsr_c, #USER|I|F ; MRS r0, cpsr
    let msr = AL | 0x0120_F000 | 1 << 16 | 1 << 25 | (USER | I | F);
    let mrs = AL | 0x010F_0000;
    let (cpu, _) = run(&[msr, mrs], 2);
    assert_eq!(cpu.mode(), USER);
    assert_eq!(cpu.r[0] & 0xFF, USER | I | F);
    // User mode cannot change the control bits, only the flags (cpsr_f).
    let msr_flags = AL | 0x0120_F000 | 1 << 19 | 1 << 25 | (0x0F | 2 << 8); // 0xF0000000
    let (cpu, _) = run(&[msr, msr_flags], 2);
    assert_eq!(cpu.cpsr >> 28, 0xF);
    assert_eq!(cpu.mode(), USER);
}
