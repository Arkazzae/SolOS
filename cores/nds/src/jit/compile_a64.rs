//! Translation of DS guest code (ARM and Thumb) into host A64 code, for the 64-bit Pi 5 and the
//! TrimUI. It works from the same decoded instructions as the A32 translator (`decode`) and
//! follows its design: a block is a straight run of guest instructions ending in a branch, and
//! the guest's registers stay in the `Cpu` between instructions, loaded into scratch registers
//! for each one.
//!
//! The guest's flags live in the host's NZCV (its bits 31-28 are the ARM's N, Z, C and V) while a
//! block runs and go back to the `Cpu` at an exit. Arithmetic maps onto the host's flag-setting
//! instructions, which have the ARM's carry and overflow; a logical instruction that sets flags
//! gets its N and Z from the result and keeps C and V, or takes C from the shifter, by merging
//! them into NZCV. What A64 has no single instruction for (a shift by a register, RRX) is left to
//! the interpreter.
//!
//! Host registers: x19 the `Cpu`, x20 the bus (for helper calls), w21 the cycles the conditional
//! instructions that ran added, x22 the flags while a helper runs (all callee-saved); w2-w5 are
//! the operands (Rn, Rm, Rs, Rd), w6-w9 scratch, x16 and x17 for a call's address and the
//! page-table lookup, w0 and w1 for the helpers' arguments and results (w0 returns the block's
//! cycles).
//!
//! The cycles are the interpreter's, as in the A32 translator.

// On a host that cannot run translated code only the tests use this.
#![cfg_attr(not(target_arch = "aarch64"), allow(dead_code))]

use super::a64::{self as a, Cond as HCond, Emitter, Op, Reg, Shift, W, X, ZR};
use super::Entry;
use super::decode::*;
use crate::cpu::Cpu;
use crate::hardware::Chain;
use std::mem::offset_of;

/// nop.
const NOP: u32 = 0xd503_201f;

const CPU: Reg = 19;
const BUS: Reg = 20;
const EXTRA: Reg = 21;
const SAVED: Reg = 22;
const A: Reg = 2;
const B: Reg = 3;
const S: Reg = 4;
const D: Reg = 5;
const T0: Reg = 6;
const T1: Reg = 7;
const T2: Reg = 8;
const T3: Reg = 9;
const CALL: Reg = 16;
const PAGE: Reg = 17;
const INDEX: Reg = 16;

fn reg_offset(n: u32) -> i32 {
    (offset_of!(Cpu, r) + 4 * n as usize) as i32
}

fn cpsr_offset() -> i32 {
    offset_of!(Cpu, cpsr) as i32
}

/// Where the read (0) or write (1) page table's address is in the `Cpu`.
fn fast_offset(write: bool) -> i32 {
    (offset_of!(Cpu, fast) + 8 * usize::from(write)) as i32
}

/// The host condition with the ARM's number (they are the same four bits).
fn hcond(n: u32) -> HCond {
    match n {
        0 => HCond::Eq,
        1 => HCond::Ne,
        2 => HCond::Hs,
        3 => HCond::Lo,
        4 => HCond::Mi,
        5 => HCond::Pl,
        6 => HCond::Vs,
        7 => HCond::Vc,
        8 => HCond::Hi,
        9 => HCond::Ls,
        10 => HCond::Ge,
        11 => HCond::Lt,
        12 => HCond::Gt,
        13 => HCond::Le,
        _ => HCond::Al,
    }
}

/// A load or store that left its fast path: the branches that lead here, where to go back to,
/// and what it calls.
struct Cold {
    branches: Vec<usize>,
    back: usize,
    call: ColdCall,
}

enum ColdCall {
    /// A memory helper for one access.
    Helper { address: Reg, store: bool, helper: usize },
    /// The whole block transfer in the interpreter; `exit` when it ends the block, with the
    /// cycles the block has spent before it.
    Interpret { opcode: u32, address: u32, exit: Option<u32>, block: bool },
}

/// The second operand of a data-processing instruction, as far as it can be worked out before
/// the instruction.
#[derive(Clone, Copy)]
enum Op2 {
    Imm(u32),
    /// The value 0 (a shift by 32 of a logical right shift).
    Zero,
    Reg(Reg),
    /// A register shifted by an amount of 1 to 31 bits the host's operand can do itself.
    Shifted(Reg, Shift),
}

/// What the shifter does to the carry flag.
#[derive(Clone, Copy)]
enum Carry {
    Same,
    Const(bool),
    /// Bit `.1` of the register `.0` (the value before it was shifted).
    Bit(Reg, u32),
}

struct Gen<'a> {
    e: Emitter,
    arm9: bool,
    thumb: bool,
    helpers: &'a Helpers,
    /// Cycles every path through the block so far has spent.
    cycles: u32,
    /// Cycles the conditional instructions could add besides.
    dynamic: u32,
    /// Whether the instruction being translated runs on a condition.
    guarded: bool,
    /// Whether the guest flags in the host's NZCV may differ from the CPU state.
    dirty: bool,
    /// The most cycles any exit has spent so far, dynamic ones included.
    longest: u32,
    /// Helper calls for the block's loads and stores, placed after its last exit.
    cold: Vec<Cold>,
    stores: bool,
    /// The guest address the block starts at.
    start: u32,
    /// Whether a jump back a little may chain too (a block that writes memory is never part of a
    /// loop the scheduler could skip), and whether one was held back.
    loops_chain: bool,
    held_back: bool,
}

impl Gen<'_> {
    fn load_guest(&mut self, host: Reg, n: u32, pc_read: u32) {
        if n == 15 {
            self.e.mov_imm(W, host, u64::from(pc_read));
        } else {
            self.e.ldr(W, host, CPU, reg_offset(n));
        }
    }

    fn store_guest(&mut self, host: Reg, n: u32) {
        self.e.str(W, host, CPU, reg_offset(n));
    }

    /// Cycles an instruction adds besides its own one: under its condition they are dynamic.
    fn extra(&mut self, n: u32) {
        if n == 0 {
            return;
        }
        if self.guarded {
            self.dynamic += n;
            self.e.alu_imm(Op::Add, W, EXTRA, EXTRA, u64::from(n));
        } else {
            self.cycles += n;
        }
    }

    fn mrs_nzcv(&mut self, rt: Reg) {
        self.e.emit(0xd53b_4200 | rt);
    }

    fn msr_nzcv(&mut self, rt: Reg) {
        self.e.emit(0xd51b_4200 | rt);
    }

    fn prologue(&mut self) {
        self.e.stp(29, 30, a::SP, -48, true);
        self.e.stp(CPU, BUS, a::SP, 16, false);
        self.e.stp(EXTRA, SAVED, a::SP, 32, false);
        self.e.mov(X, CPU, 0);
        self.e.mov(X, BUS, 1);
        self.e.mov_imm(W, EXTRA, 0);
        // Where a block that follows another one comes in (six words from the start): the cycles
        // so far are in w21 already and the guest's flags are in the CPU state. The clock the
        // accesses see is that of this block's start; a block that stores says so (the two words
        // after are patched in).
        self.e.ldr(X, 1, BUS, 0); // the bus's Hardware, which starts with the chain's cells
        self.e.str(W, EXTRA, 1, offset_of!(Chain, spent) as i32);
        self.e.emit(NOP);
        self.e.emit(NOP);
        self.e.ldr(W, 0, CPU, cpsr_offset());
        self.msr_nzcv(0);
    }

    /// Whether going to `target` from this block turns back a little: the scheduler watches such
    /// a jump to find loops that wait for something, so the block returns to it.
    fn turns_back(&mut self, target: u32) -> bool {
        let turns = self.start.wrapping_sub(target) <= 128;
        if turns && !self.loops_chain {
            self.held_back = true;
            return true;
        }
        false
    }

    /// Leaves through the chain code with the key (the address, the Thumb state in bit 0) in w0
    /// and the flags in the CPU state.
    fn chain_to(&mut self, cycles: u32) {
        if !self.e.alu_imm(Op::Add, W, EXTRA, EXTRA, u64::from(cycles)) {
            self.e.mov_imm(W, T0, u64::from(cycles));
            self.e.alu(Op::Add, W, EXTRA, EXTRA, T0);
        }
        self.e.mov_imm(X, CALL, self.helpers.stub as u64);
        self.e.br(CALL);
    }

    /// Calls a helper with its arguments already in place; the guest flags survive it.
    fn call(&mut self, helper: usize) {
        self.e.mov_imm(X, CALL, helper as u64);
        self.mrs_nzcv(SAVED);
        self.e.blr(CALL);
        self.msr_nzcv(SAVED);
    }

    fn write_back_flags(&mut self) {
        if !self.dirty {
            return;
        }
        self.mrs_nzcv(0);
        self.e.ldr(W, 1, CPU, cpsr_offset());
        self.e.alu_imm(Op::And, W, 1, 1, 0x0fff_ffff);
        self.e.alu(Op::Orr, W, 1, 1, 0);
        self.e.str(W, 1, CPU, cpsr_offset());
    }

    fn finish(&mut self, cycles: u32) {
        self.e.mov_imm(W, 0, u64::from(cycles));
        self.e.alu(Op::Add, W, 0, 0, EXTRA);
        self.e.ldp(EXTRA, SAVED, a::SP, 32, false);
        self.e.ldp(CPU, BUS, a::SP, 16, false);
        self.e.ldp(29, 30, a::SP, 48, true);
        self.e.ret();
    }

    /// Leaves for guest address `target` (which a branch just computed) having spent `cycles`.
    fn exit_to(&mut self, target: u32, cycles: u32) {
        self.note_exit(cycles);
        if self.helpers.stub != 0 && !self.turns_back(target) {
            self.write_back_flags();
            self.e.mov_imm(W, 0, u64::from(target | u32::from(self.thumb)));
            self.chain_to(cycles);
            return;
        }
        self.e.mov_imm(W, T0, u64::from(target));
        self.store_guest(T0, 15);
        self.write_back_flags();
        self.finish(cycles);
    }

    /// Leaves for the guest address in host register `reg`, its low bits cleared.
    fn exit_reg(&mut self, reg: Reg, mask: u32, cycles: u32) {
        self.note_exit(cycles);
        assert!(self.e.alu_imm(Op::And, W, reg, reg, u64::from(!mask)));
        if self.helpers.stub != 0 {
            self.write_back_flags();
            // (A return or a table jump, not a loop for the scheduler to watch.)
            if self.thumb {
                self.e.alu_imm(Op::Orr, W, 0, reg, 1);
            } else {
                self.e.mov(W, 0, reg);
            }
            self.chain_to(cycles);
            return;
        }
        self.store_guest(reg, 15);
        self.write_back_flags();
        self.finish(cycles);
    }

    fn note_exit(&mut self, cycles: u32) {
        self.longest = self.longest.max(cycles + self.dynamic);
    }

    /// Branches over what follows when the condition fails; patched by `unguard`.
    fn guard(&mut self, cond: u32) -> Option<usize> {
        self.guarded = cond != AL;
        (cond != AL).then(|| self.e.b(hcond(cond ^ 1)))
    }

    fn unguard(&mut self, guard: Option<usize>) {
        if let Some(branch) = guard {
            self.e.patch_here(branch);
        }
        self.guarded = false;
    }

    // ---- data processing ----------------------------------------------------------------

    /// Puts the second operand's value in a register (a shifted one or an immediate through
    /// scratch), for the operations A64 has no shifted or immediate form of.
    fn materialize(&mut self, op2: Op2) -> Reg {
        match op2 {
            Op2::Reg(r) => r,
            Op2::Zero => ZR,
            Op2::Imm(v) => {
                self.e.mov_imm(W, T0, u64::from(v));
                T0
            }
            Op2::Shifted(r, shift) => {
                match shift {
                    Shift::Lsl(n) => self.e.lsl(W, S, r, n),
                    Shift::Lsr(n) => self.e.lsr(W, S, r, n),
                    Shift::Asr(n) => self.e.asr(W, S, r, n),
                }
                S
            }
        }
    }

    /// The operand of an ARM data-processing word and what its shifter does to the carry. (A
    /// shift by a register or RRX never gets here.)
    fn operand(&mut self, word: u32, pc_read: u32) -> (Op2, Carry) {
        if word & 1 << 25 != 0 {
            let rotation = (word >> 8 & 15) * 2;
            let value = (word & 0xff).rotate_right(rotation);
            let carry = if rotation == 0 { Carry::Same } else { Carry::Const(value >> 31 != 0) };
            return (Op2::Imm(value), carry);
        }
        self.load_guest(B, word & 15, pc_read);
        let amount = word >> 7 & 31;
        match (word >> 5 & 3, amount) {
            (0, 0) => (Op2::Reg(B), Carry::Same),
            (0, n) => (Op2::Shifted(B, Shift::Lsl(n)), Carry::Bit(B, 32 - n)),
            (1, 0) => (Op2::Zero, Carry::Bit(B, 31)),
            (1, n) => (Op2::Shifted(B, Shift::Lsr(n)), Carry::Bit(B, n - 1)),
            (2, 0) => (Op2::Shifted(B, Shift::Asr(31)), Carry::Bit(B, 31)),
            (2, n) => (Op2::Shifted(B, Shift::Asr(n)), Carry::Bit(B, n - 1)),
            (_, n) => {
                self.e.ror(W, S, B, n);
                (Op2::Reg(S), Carry::Bit(B, n - 1))
            }
        }
    }

    /// Whether the interpreter has to run this data-processing word: a shift by a register, or
    /// RRX (ROR by an immediate 0).
    fn dp_for_interpreter(word: u32) -> bool {
        word & 1 << 25 == 0 && (word & 0x10 != 0 || (word >> 5 & 3 == 3 && word >> 7 & 31 == 0))
    }

    /// N and Z from the value in `result`, and C and V kept, with C from the shifter when it has
    /// a say. The flags of the instruction that made `result` must still be the guest's.
    fn logical_flags(&mut self, flag_setter: impl FnOnce(&mut Self), carry: Carry) {
        self.mrs_nzcv(T1);
        match carry {
            Carry::Same => {
                self.e.alu_imm(Op::And, W, T1, T1, 0x3000_0000);
            }
            Carry::Const(c) => {
                self.e.alu_imm(Op::And, W, T1, T1, 0x1000_0000);
                if c {
                    self.e.alu_imm(Op::Orr, W, T1, T1, 0x2000_0000);
                }
            }
            Carry::Bit(source, bit) => {
                self.e.alu_imm(Op::And, W, T1, T1, 0x1000_0000);
                self.e.lsr(W, T0, source, bit);
                self.e.bfi(W, T1, T0, 29, 1);
            }
        }
        flag_setter(self);
        self.mrs_nzcv(T2);
        self.e.alu(Op::Orr, W, T2, T2, T1);
        self.msr_nzcv(T2);
        self.dirty = true;
    }

    fn data_processing(&mut self, word: u32, cond: u32, pc_read: u32) -> Option<bool> {
        let opcode = word >> 21 & 15;
        let (rn, rd) = (word >> 16 & 15, word >> 12 & 15);
        let sets = word & 1 << 20 != 0;
        let compare = (8..12).contains(&opcode);
        let uses_rn = opcode != 13 && opcode != 15;
        let writes = !compare;
        if writes && rd == 15 && (sets || cond != AL) {
            return None;
        }
        if uses_rn {
            self.load_guest(A, rn, pc_read);
        }
        let (op2, carry) = self.operand(word, pc_read);
        let flags = sets || compare;
        let dest = if writes { D } else { ZR };
        match opcode {
            // SUB, ADD, CMP and CMN: the host's own operations, flags and all.
            2 | 4 | 10 | 11 => {
                let add = opcode == 4 || opcode == 11;
                let op = match (add, flags) {
                    (true, true) => Op::Adds,
                    (true, false) => Op::Add,
                    (false, true) => Op::Subs,
                    (false, false) => Op::Sub,
                };
                match op2 {
                    Op2::Imm(v) => {
                        if !self.e.alu_imm(op, W, dest, A, u64::from(v)) {
                            self.e.mov_imm(W, T0, u64::from(v));
                            self.e.alu(op, W, dest, A, T0);
                        }
                    }
                    Op2::Zero => self.e.alu(op, W, dest, A, ZR),
                    Op2::Reg(r) => self.e.alu(op, W, dest, A, r),
                    Op2::Shifted(r, shift) => self.e.alu_shifted(op, W, dest, A, r, shift),
                }
                self.dirty |= flags;
            }
            // RSB: the operand minus Rn.
            3 => {
                let r = self.materialize(op2);
                let op = if flags { Op::Subs } else { Op::Sub };
                self.e.alu(op, W, dest, r, A);
                self.dirty |= flags;
            }
            // ADC, SBC and RSC.
            5..=7 => {
                let r = self.materialize(op2);
                match (opcode, flags) {
                    (5, false) => self.e.adc(D, A, r),
                    (5, true) => self.e.adcs(D, A, r),
                    (6, false) => self.e.sbc(D, A, r),
                    (6, true) => self.e.sbcs(D, A, r),
                    (_, false) => self.e.sbc(D, r, A),
                    (_, true) => self.e.sbcs(D, r, A),
                }
                self.dirty |= flags;
            }
            // The logical operations.
            _ => self.logical(opcode, flags, op2, carry),
        }
        if !writes {
            return Some(false);
        }
        if rd == 15 {
            // A branch: r15 gets the result, cleared to the instruction set's alignment.
            let mask = if self.thumb { 1 } else { 3 };
            let cycles = self.cycles + 2;
            self.exit_reg(D, mask, cycles);
            return Some(true);
        }
        self.store_guest(D, rd);
        Some(false)
    }

    /// AND, EOR, TST, TEQ, ORR, MOV, BIC and MVN.
    fn logical(&mut self, opcode: u32, flags: bool, op2: Op2, carry: Carry) {
        // MOV and MVN of an immediate: the value, and so N and Z, are known now.
        if let (13 | 15, Op2::Imm(v)) = (opcode, op2) {
            let value = if opcode == 15 { !v } else { v };
            self.e.mov_imm(W, D, u64::from(value));
            if flags {
                let nz = (value >> 31) << 31 | u32::from(value == 0) << 30;
                self.mrs_nzcv(T1);
                // C and V stay, or V stays and C is the shifter's.
                match carry {
                    Carry::Const(c) => {
                        self.e.alu_imm(Op::And, W, T1, T1, 0x1000_0000);
                        if c {
                            self.e.alu_imm(Op::Orr, W, T1, T1, 0x2000_0000);
                        }
                    }
                    _ => {
                        self.e.alu_imm(Op::And, W, T1, T1, 0x3000_0000);
                    }
                }
                if nz != 0 {
                    assert!(self.e.alu_imm(Op::Orr, W, T1, T1, u64::from(nz)));
                }
                self.msr_nzcv(T1);
                self.dirty = true;
            }
            return;
        }
        let compare = opcode == 8 || opcode == 9;
        let res = if compare { T3 } else { D };
        let op = match opcode {
            0 | 8 => Op::And,
            1 | 9 => Op::Eor,
            12 | 13 => Op::Orr,
            _ => Op::Bic,
        };
        // TST sets the flags with its own AND; the others make the result, then the flags.
        let tst = opcode == 8;
        let flagged = |g: &mut Self, r: Reg| g.logical_flags(|g| g.e.cmn(W, r, 0), carry);
        match opcode {
            // MOV and MVN: the operand itself, or its complement.
            13 | 15 => {
                match (op2, opcode) {
                    (Op2::Imm(_), _) => unreachable!("done above"),
                    (Op2::Zero, 13) => self.e.mov_imm(W, D, 0),
                    (Op2::Zero, _) => self.e.mov_imm(W, D, 0xffff_ffff),
                    (Op2::Reg(r), 13) => self.e.mov(W, D, r),
                    (Op2::Reg(r), _) => self.e.alu(Op::Orn, W, D, ZR, r),
                    (Op2::Shifted(r, shift), 13) => match shift {
                        Shift::Lsl(n) => self.e.lsl(W, D, r, n),
                        Shift::Lsr(n) => self.e.lsr(W, D, r, n),
                        Shift::Asr(n) => self.e.asr(W, D, r, n),
                    },
                    (Op2::Shifted(r, shift), _) => self.e.alu_shifted(Op::Orn, W, D, ZR, r, shift),
                }
                if flags {
                    flagged(self, D);
                }
            }
            _ => {
                let target = if tst { ZR } else { res };
                let setting = tst && flags;
                let alu_op = if setting { Op::Ands } else { op };
                // The operation first; with TST its flags are the ones to merge.
                let emit_op = |g: &mut Self| match op2 {
                    Op2::Imm(v) => {
                        if !g.e.alu_imm(alu_op, W, target, A, u64::from(v)) {
                            g.e.mov_imm(W, T0, u64::from(v));
                            g.e.alu(alu_op, W, target, A, T0);
                        }
                    }
                    Op2::Zero => g.e.alu(alu_op, W, target, A, ZR),
                    Op2::Reg(r) => g.e.alu(alu_op, W, target, A, r),
                    Op2::Shifted(r, shift) => g.e.alu_shifted(alu_op, W, target, A, r, shift),
                };
                if setting {
                    // (The merge reads the old flags first, then the AND makes the new N and Z.)
                    self.logical_flags(emit_op, carry);
                } else {
                    emit_op(self);
                    if flags {
                        flagged(self, res);
                    }
                }
            }
        }
    }

    // ---- loads and stores ---------------------------------------------------------------

    fn memory(&mut self, m: Mem, pc_read: u32) -> Option<bool> {
        self.stores |= !m.load;
        self.load_guest(A, m.rn, pc_read);
        // B: the address the base moves to.
        match m.offset {
            Offset::Imm(n) => {
                let op = if m.up { Op::Add } else { Op::Sub };
                if !self.e.alu_imm(op, W, B, A, u64::from(n)) {
                    self.e.mov_imm(W, S, u64::from(n));
                    self.e.alu(op, W, B, A, S);
                }
            }
            Offset::Reg { rm, shift } => {
                // The register is shifted by an immediate; RRX is the interpreter's.
                self.load_guest(S, rm, pc_read);
                // (The field keeps the word's bit positions: amount in 11-7, type in 6-5.)
                let amount = shift >> 7 & 31;
                let op = if m.up { Op::Add } else { Op::Sub };
                match (shift >> 5 & 3, amount) {
                    (0, 0) => self.e.alu(op, W, B, A, S),
                    (0, n) => self.e.alu_shifted(op, W, B, A, S, Shift::Lsl(n)),
                    (1, 0) => self.e.alu(op, W, B, A, ZR),
                    (1, n) => self.e.alu_shifted(op, W, B, A, S, Shift::Lsr(n)),
                    (2, 0) => self.e.alu_shifted(op, W, B, A, S, Shift::Asr(31)),
                    (2, n) => self.e.alu_shifted(op, W, B, A, S, Shift::Asr(n)),
                    (_, n) => {
                        self.e.ror(W, T0, S, n);
                        self.e.alu(op, W, B, A, T0);
                    }
                }
            }
        }
        let address = if m.pre { B } else { A };
        if !m.load {
            self.load_guest(D, m.rd, pc_read.wrapping_add(4));
        }
        // The base is written back before the access, so a load into the base wins.
        if m.writeback {
            self.store_guest(B, m.rn);
        }
        let h = self.helpers;
        let arm9 = usize::from(self.arm9);
        let helper = match (m.load, m.size, m.signed) {
            (true, 4, _) => h.ld32,
            (true, 2, false) => h.ld16[arm9],
            (true, 2, true) => h.ld16s[arm9],
            (true, _, false) => h.ld8,
            (true, _, true) => h.ld8s,
            (false, 4, _) => h.st32,
            (false, 2, _) => h.st16,
            (false, _, _) => h.st8,
        };
        let pages = if m.load { h.read_pages } else { h.write_pages };
        // (A condition has been tested by the guard around this already.)
        if pages != 0 {
            self.fast_access(&m, address, helper);
        } else {
            self.e.mov(X, 0, BUS);
            self.e.mov(W, 1, address);
            if !m.load {
                self.e.mov(W, 2, D);
            }
            self.call(helper);
        }
        if m.load {
            self.store_guest(0, m.rd);
        }
        // A load adds its access and an internal cycle, a store its access.
        self.extra(if m.load { 2 } else { 1 });
        Some(false)
    }

    /// An access to RAM straight through the page table; anything else (no RAM behind the page,
    /// an address past the table or not aligned) jumps to a helper call after the block's last
    /// exit. A load leaves its value in w0. Nothing here touches the flags.
    fn fast_access(&mut self, m: &Mem, address: Reg, helper: usize) {
        let mut cold = Vec::new();
        // Past the table (64 MiB in 4 KiB pages): some of the top six bits are set.
        self.e.lsr(W, INDEX, address, 26);
        cold.push(self.e.cbz(true, W, INDEX));
        match m.size {
            2 => cold.push(self.e.tbz(true, address, 0)),
            4 => {
                self.e.alu_imm(Op::And, W, INDEX, address, 3);
                cold.push(self.e.cbz(true, W, INDEX));
            }
            _ => {}
        }
        self.e.lsr(W, INDEX, address, 12);
        self.e.ldr(X, PAGE, CPU, fast_offset(!m.load));
        // ldr x17, [x17, x16, lsl #3]
        self.e.emit(0xf860_7800 | INDEX << 16 | PAGE << 5 | PAGE);
        cold.push(self.e.cbz(false, X, PAGE));
        self.e.alu_imm(Op::And, W, INDEX, address, 0xfff);
        match (m.load, m.size, m.signed) {
            (true, 4, _) => self.e.ldr_reg(W, 0, PAGE, INDEX),
            (true, 2, false) => self.e.ldrh_reg(0, PAGE, INDEX),
            (true, 2, true) => self.e.ldrsh_reg(0, PAGE, INDEX),
            (true, _, false) => self.e.ldrb_reg(0, PAGE, INDEX),
            (true, _, true) => self.e.ldrsb_reg(0, PAGE, INDEX),
            (false, 4, _) => self.e.str_reg(W, D, PAGE, INDEX),
            (false, 2, _) => self.e.strh_reg(D, PAGE, INDEX),
            (false, _, _) => self.e.strb_reg(D, PAGE, INDEX),
        }
        let back = self.e.here();
        self.cold.push(Cold { branches: cold, back, call: ColdCall::Helper { address, store: !m.load, helper } });
    }

    /// The helper calls of the accesses that left their fast paths.
    fn finish_cold(&mut self) {
        for cold in std::mem::take(&mut self.cold) {
            for branch in cold.branches {
                self.e.patch_here(branch);
            }
            match cold.call {
                ColdCall::Helper { address, store, helper } => {
                    self.e.mov(X, 0, BUS);
                    self.e.mov(W, 1, address);
                    if store {
                        self.e.mov(W, 2, D);
                    }
                    self.call(helper);
                }
                ColdCall::Interpret { opcode, address, exit, block } => {
                    self.e.mov(X, 0, CPU);
                    self.e.mov(X, 1, BUS);
                    self.e.mov_imm(W, 2, u64::from(opcode));
                    self.e.mov_imm(W, 3, u64::from(address | u32::from(self.thumb)));
                    self.e.mov_imm(X, CALL, if block { self.helpers.block } else { self.helpers.interp } as u64);
                    // (An exit has the flags in the CPU already; the rest need them back.)
                    if exit.is_none() {
                        self.mrs_nzcv(SAVED);
                    }
                    self.e.blr(CALL);
                    self.e.alu(Op::Add, W, EXTRA, EXTRA, 0);
                    if let Some(cycles) = exit {
                        self.finish(cycles);
                        continue;
                    }
                    self.msr_nzcv(SAVED);
                }
            }
            let back = self.e.b(HCond::Al);
            self.e.patch(back, cold.back);
        }
    }

    /// A block transfer straight through the page table when it is aligned and inside one page
    /// of RAM; otherwise (and for what is not worth the code: a condition, the ARM7, r15 stored
    /// or the base stored) the interpreter runs it. Registers and cycles as the interpreter's.
    fn transfer(&mut self, t: &Transfer, d: &Decoded) -> Option<bool> {
        self.stores |= !t.load;
        let address = d.pc_read.wrapping_sub(if self.thumb { 4 } else { 8 });
        let ends = t.load && t.list & 1 << 15 != 0;
        let pages = if t.load { self.helpers.read_pages } else { self.helpers.write_pages };
        // (The ARM7's LDM of the pc stays in the interpreter: it does not change the instruction set.)
        let native = d.cond == AL
            && (self.arm9 || !ends)
            && pages != 0
            && t.list != 0
            && t.rn != 15
            && (t.load || t.list & (1 << 15 | 1 << t.rn) == 0);
        if !native {
            return self.interpret(d.opcode, address, ends);
        }
        if ends {
            // The exit (and the interpreter, should it take over) wants them in the CPU.
            self.write_back_flags();
            self.dirty = false;
        }
        let count = t.list.count_ones();
        let bytes = 4 * count;
        self.load_guest(A, t.rn, d.pc_read);
        self.e.alu_imm(if t.up { Op::Add } else { Op::Sub }, W, B, A, u64::from(bytes));
        // S: the lowest address, whichever way the base moves.
        match (t.pre, t.up) {
            (false, true) => self.e.mov(W, S, A),
            (true, true) => {
                self.e.alu_imm(Op::Add, W, S, A, 4);
            }
            (false, false) => {
                self.e.alu_imm(Op::Add, W, S, B, 4);
            }
            (true, false) => self.e.mov(W, S, B),
        }
        let mut cold = Vec::new();
        // Past the table, unaligned, or across a page.
        self.e.lsr(W, INDEX, S, 26);
        cold.push(self.e.cbz(true, W, INDEX));
        self.e.alu_imm(Op::And, W, INDEX, S, 3);
        cold.push(self.e.cbz(true, W, INDEX));
        self.e.alu_imm(Op::Add, W, INDEX, S, u64::from(bytes - 1));
        self.e.alu(Op::Eor, W, INDEX, INDEX, S);
        self.e.lsr(W, INDEX, INDEX, 12);
        cold.push(self.e.cbz(true, W, INDEX));
        self.e.lsr(W, INDEX, S, 12);
        self.e.ldr(X, PAGE, CPU, fast_offset(!t.load));
        self.e.emit(0xf860_7800 | INDEX << 16 | PAGE << 5 | PAGE);
        cold.push(self.e.cbz(false, X, PAGE));
        self.e.alu_imm(Op::And, W, INDEX, S, 0xfff);
        self.e.alu(Op::Add, X, PAGE, PAGE, INDEX);
        if t.load && t.writeback {
            // First: a base in the list ends up with what was loaded.
            self.store_guest(B, t.rn);
        }
        let target = T0;
        for (i, n) in (0..16).filter(|n| t.list & 1 << n != 0).enumerate() {
            let at = 4 * i as i32;
            match (t.load, n) {
                (true, 15) => self.e.ldr(W, target, PAGE, at),
                (true, _) => {
                    self.e.ldr(W, T1, PAGE, at);
                    self.store_guest(T1, n);
                }
                (false, _) => {
                    self.e.ldr(W, T1, CPU, reg_offset(n));
                    self.e.str(W, T1, PAGE, at);
                }
            }
        }
        if !t.load && t.writeback {
            self.store_guest(B, t.rn);
        }
        // One cycle, one for each access and, for a load, an internal one.
        let cycles = 1 + count + u32::from(t.load);
        self.dynamic += cycles;
        self.e.alu_imm(Op::Add, W, EXTRA, EXTRA, u64::from(cycles));
        if ends {
            let exit = Some(self.cycles);
            let here = self.e.here();
            self.cold.push(Cold { branches: cold, back: here, call: ColdCall::Interpret { opcode: d.opcode, address, exit, block: false } });
            // The loaded PC: a jump, to Thumb when bit 0 is set (ARMv5 interworking).
            self.e.mov(W, S, target);
            return self.exchange(S, None, None);
        }
        let back = self.e.here();
        self.cold.push(Cold { branches: cold, back, call: ColdCall::Interpret { opcode: d.opcode, address, exit: None, block: !self.thumb } });
        Some(false)
    }

    // ---- branches -----------------------------------------------------------------------

    /// Leaves for the address in `target`, whose bit 0 picks the instruction set (Thumb when
    /// set), the link register first set to `link`; what follows `guard` goes on.
    fn exchange(&mut self, target: Reg, link: Option<u32>, guard: Option<usize>) -> Option<bool> {
        if let Some(lr) = link {
            self.e.mov_imm(W, T0, u64::from(lr));
            self.store_guest(T0, 14);
        }
        self.write_back_flags();
        // The T bit of the CPSR is bit 0 of the target.
        self.e.alu_imm(Op::And, W, T0, target, 1);
        self.e.ldr(W, T1, CPU, cpsr_offset());
        self.e.bfi(W, T1, T0, 5, 1);
        self.e.str(W, T1, CPU, cpsr_offset());
        // (The Thumb bit goes into the key, if the chain code gets it.)
        self.e.mov(W, T2, T0);
        // Clear bit 0 for Thumb, bits 0 and 1 for ARM: the mask is 1, or 3 for an ARM target.
        self.e.alu_imm(Op::Eor, W, T0, T0, 1);
        self.e.lsl(W, T0, T0, 1);
        self.e.alu_imm(Op::Orr, W, T0, T0, 1);
        self.e.alu(Op::Bic, W, target, target, T0);
        let cycles = self.cycles + 2;
        self.note_exit(cycles);
        if self.helpers.stub != 0 {
            self.e.alu(Op::Orr, W, 0, target, T2);
            self.chain_to(cycles);
        } else {
            self.store_guest(target, 15);
            self.finish(cycles);
        }
        match guard {
            Some(branch) => {
                self.e.patch_here(branch);
                Some(false)
            }
            None => Some(true),
        }
    }

    fn branch_register(&mut self, rm: u32, link: Option<u32>, cond: u32, pc_read: u32) -> Option<bool> {
        let guard = self.guard(cond);
        self.guarded = false;
        self.load_guest(S, rm, pc_read);
        self.exchange(S, link, guard)
    }

    /// Runs `opcode` in the interpreter (its own cycles, condition and all); the guest flags go
    /// to the CPU first and come back after.
    fn interpret(&mut self, opcode: u32, address: u32, ends: bool) -> Option<bool> {
        self.interpret_with(opcode, address, ends, self.helpers.interp)
    }

    /// The same through `helper`, which takes the interpreter's arguments.
    fn interpret_with(&mut self, opcode: u32, address: u32, ends: bool, helper: usize) -> Option<bool> {
        self.stores = true;
        self.write_back_flags();
        self.dirty = false;
        self.e.mov(X, 0, CPU);
        self.e.mov(X, 1, BUS);
        self.e.mov_imm(W, 2, u64::from(opcode));
        self.e.mov_imm(W, 3, u64::from(address | u32::from(self.thumb)));
        self.e.mov_imm(X, CALL, helper as u64);
        self.e.blr(CALL);
        self.e.alu(Op::Add, W, EXTRA, EXTRA, 0);
        // A worst case for the budget: a block transfer of all sixteen registers.
        self.dynamic += 24;
        if ends {
            self.note_exit(self.cycles);
            self.finish(self.cycles);
            return Some(true);
        }
        self.e.ldr(W, 0, CPU, cpsr_offset());
        self.msr_nzcv(0);
        Some(false)
    }

    /// The cycles of a multiply by the register `rs`: 1 to 4 for how many of its bytes matter (a
    /// negative number counts as its complement), added to w21, and `extra` more.
    fn multiply_cycles(&mut self, rs: Reg, extra: u32) {
        self.dynamic += 4 + extra;
        self.e.alu_shifted(Op::Eor, W, 0, rs, rs, Shift::Asr(31));
        self.e.clz(W, 0, 0);
        self.e.lsr(W, 1, 0, 3);
        // 4 - min(3, clz / 8), as x - x / 4 for x = 0..4.
        self.e.alu_shifted(Op::Sub, W, 0, 1, 1, Shift::Lsr(2));
        self.e.mov_imm(W, 1, u64::from(4 + extra));
        self.e.alu(Op::Sub, W, 0, 1, 0);
        self.e.alu(Op::Add, W, EXTRA, EXTRA, 0);
    }

    /// MUL and MLA (the flags for MULS and MLAS), CLZ and Thumb's MUL, in the block. Whether it did.
    fn multiply(&mut self, opcode: u32, pc_read: u32) -> bool {
        if self.thumb {
            if opcode & 0xffc0 != 0x4340 {
                return false;
            }
            // MUL rd, rm: rd * rm into rd, N and Z set; the multiplier is rd's old value.
            let (rd, rm) = (opcode & 7, opcode >> 3 & 7);
            self.cycles += 1;
            self.load_guest(S, rd, pc_read);
            self.load_guest(B, rm, pc_read);
            self.multiply_cycles(S, 0);
            self.e.mul(W, D, B, S);
            self.store_guest(D, rd);
            self.logical_flags(|g| g.e.alu(Op::Ands, W, ZR, D, D), Carry::Same);
            return true;
        }
        let (rd, rn, rs, rm) = (opcode >> 16 & 15, opcode >> 12 & 15, opcode >> 8 & 15, opcode & 15);
        if opcode & 0x0fff_0ff0 == 0x016f_0f10 && self.arm9 && rn != 15 && rm != 15 {
            // CLZ rn, rm (its fields are in the usual places of another format).
            self.cycles += 1;
            self.load_guest(B, rm, pc_read);
            self.e.clz(W, D, B);
            self.store_guest(D, rn);
            return true;
        }
        if opcode & 0x0fc0_00f0 != 0x90 || [rd, rs, rm].contains(&15) {
            return false;
        }
        let accumulate = opcode & 1 << 21 != 0;
        if accumulate && rn == 15 {
            return false;
        }
        let sets = opcode & 1 << 20 != 0;
        self.cycles += 1;
        self.load_guest(B, rm, pc_read);
        self.load_guest(S, rs, pc_read);
        self.multiply_cycles(S, u32::from(accumulate));
        self.e.mul(W, D, B, S);
        if accumulate {
            self.load_guest(A, rn, pc_read);
            self.e.alu(Op::Add, W, D, D, A);
        }
        self.store_guest(D, rd);
        if sets {
            self.logical_flags(|g| g.e.alu(Op::Ands, W, ZR, D, D), Carry::Same);
        }
        true
    }

    /// Translates one instruction; `Some(true)` when the block ends there, `None` when the
    /// translator leaves it to the interpreter (nothing of it is kept).
    fn translate_one(&mut self, d: &Decoded) -> Option<bool> {
        let address = d.pc_read.wrapping_sub(if self.thumb { 4 } else { 8 });
        if let Insn::Interp { opcode, ends } = d.insn {
            // The status registers that are not the block's own: a small helper, not the interpreter.
            if !ends
                && !self.thumb
                && d.cond == AL
                && (opcode & 0x0fbf_0fff == 0x010f_0000 || opcode & 0x0fb0_fff0 == 0x0120_f000 || opcode & 0x0fb0_f000 == 0x0320_f000)
            {
                return self.interpret_with(opcode, address, false, self.helpers.psr);
            }
            if !ends && d.cond == AL && self.multiply(opcode, d.pc_read) {
                return Some(false);
            }
            // Cache and TLB maintenance (MCR p15, c7 and c8, the ones that do not wait for an
            // interrupt) does nothing but count as a write to the coprocessor.
            let (crn, crm, opc2) = (opcode >> 16 & 15, opcode & 15, opcode >> 5 & 7);
            let maintenance = opcode & 0x0f10_0f10 == 0x0e00_0f10
                && opcode & 0x00e0_0000 == 0
                && (crn == 8 || crn == 7 && !matches!((crm, opc2), (0, 4) | (8, 2)));
            if ends && !self.thumb && self.arm9 && d.cond == AL && maintenance {
                self.cycles += 1;
                self.e.ldr(W, 0, CPU, offset_of!(Cpu, cp15_writes) as i32);
                self.e.alu_imm(Op::Add, W, 0, 0, 1);
                self.e.str(W, 0, CPU, offset_of!(Cpu, cp15_writes) as i32);
                return Some(false);
            }
            return self.interpret(opcode, address, ends);
        }
        if let Insn::Transfer(t) = &d.insn {
            return self.transfer(t, d);
        }
        if let Insn::Dp(word) = d.insn
            && Self::dp_for_interpreter(word)
        {
            // (A write to r15 jumps, which ends the block.)
            let jumps = !(8..12).contains(&(word >> 21 & 15)) && word >> 12 & 15 == 15;
            return self.interpret(d.opcode, address, jumps);
        }
        self.cycles += 1;
        match &d.insn {
            Insn::Dp(word) => {
                let guard = self.guard(d.cond);
                let end = self.data_processing(*word, d.cond, d.pc_read);
                self.unguard(guard);
                end
            }
            Insn::Mem(m) => {
                let guard = self.guard(d.cond);
                let end = self.memory(*m, d.pc_read);
                self.unguard(guard);
                end
            }
            Insn::Branch { target, link } => {
                let guard = self.guard(d.cond);
                self.guarded = false;
                // A Thumb BL is two instructions to the interpreter, each a cycle.
                if d.size == 4 && self.thumb {
                    self.cycles += 1;
                }
                if let Some(lr) = link {
                    self.e.mov_imm(W, T0, u64::from(*lr));
                    self.store_guest(T0, 14);
                }
                let cycles = self.cycles + 2;
                self.exit_to(*target, cycles);
                match guard {
                    Some(branch) => {
                        self.e.patch_here(branch);
                        Some(false)
                    }
                    None => Some(true),
                }
            }
            Insn::BranchReg { rm, link } => self.branch_register(*rm, *link, d.cond, d.pc_read),
            Insn::BranchExchange { target, link } => {
                // A Thumb BLX is two instructions to the interpreter, each a cycle.
                if d.size == 4 && self.thumb {
                    self.cycles += 1;
                }
                self.e.mov_imm(W, S, u64::from(*target));
                self.exchange(S, Some(*link), None)
            }
            Insn::Interp { .. } | Insn::Transfer(_) => unreachable!("handled above"),
        }
    }
}

/// Translates the guest code at `address` (`source` starts there) in the instruction set `thumb`
/// picks, up to `limit` instructions; an empty translation if even the first one is left to the
/// interpreter. The host code is built in `words` (emptied first), so a caller can hand the
/// same buffer back each time instead of growing a new one.
pub fn translate(
    source: &[u8], address: u32, thumb: bool, arm9: bool, helpers: &Helpers, limit: u32, words: Vec<u32>,
) -> Translation {
    let (translation, held_back) = translate_pass(source, address, thumb, arm9, helpers, limit, words, helpers.chain_loops);
    if held_back && translation.stores {
        // A loop that writes memory changes the state every trip: nothing for the scheduler to
        // skip, so it may as well chain.
        return translate_pass(source, address, thumb, arm9, helpers, limit, Vec::new(), true).0;
    }
    translation
}

/// One go at the translation; whether a jump back a little was returned to the scheduler.
#[allow(clippy::too_many_arguments)]
fn translate_pass(
    source: &[u8], address: u32, thumb: bool, arm9: bool, helpers: &Helpers, limit: u32, mut words: Vec<u32>,
    loops_chain: bool,
) -> (Translation, bool) {
    words.clear();
    let e = Emitter { code: words };
    let mut g = Gen {
        e,
        arm9,
        thumb,
        helpers,
        cycles: 0,
        dynamic: 0,
        guarded: false,
        dirty: false,
        longest: 0,
        cold: Vec::new(),
        stores: false,
        start: address,
        loops_chain,
        held_back: false,
    };
    g.prologue();
    let (mut at, mut count, mut ended) = (0usize, 0u32, false);
    while count < limit {
        let pc = address.wrapping_add(at as u32);
        let decoded = if thumb {
            halfword(source, at).and_then(|h| decode_thumb(h, halfword(source, at + 2), pc, arm9))
        } else {
            word(source, at).and_then(|w| decode_arm(w, pc, arm9))
        };
        let Some(decoded) = decoded else { break };
        let mark = (g.e.code.len(), g.cycles, g.dynamic, g.dirty, g.longest, g.cold.len());
        match g.translate_one(&decoded) {
            None => {
                g.e.code.truncate(mark.0);
                (g.cycles, g.dynamic, g.dirty, g.longest) = (mark.1, mark.2, mark.3, mark.4);
                g.cold.truncate(mark.5);
                break;
            }
            Some(end) => {
                at += decoded.size as usize;
                count += if decoded.size == 4 && thumb { 2 } else { 1 };
                if end {
                    ended = true;
                    break;
                }
            }
        }
    }
    if count == 0 {
        g.e.code.clear();
        return (Translation { words: g.e.code, bytes: 0, instructions: 0, stores: false, max_cycles: 0 }, false);
    }
    if !ended {
        let next = address.wrapping_add(at as u32);
        let cycles = g.cycles;
        g.exit_to(next, cycles);
    }
    let longest = g.longest.max(g.cycles + g.dynamic);
    g.finish_cold();
    if g.stores {
        // The chain's tally of blocks that may have written (x1 is the Hardware, see the prologue).
        let mut patch = Emitter::default();
        patch.mov_imm(W, 2, 1);
        patch.str(W, 2, 1, offset_of!(Chain, stored) as i32);
        g.e.code[8] = patch.code[0];
        g.e.code[9] = patch.code[1];
    }
    let held_back = g.held_back;
    (Translation { stores: g.stores, words: g.e.code, bytes: at, instructions: count, max_cycles: longest }, held_back)
}

/// The code every block exit that knows where the guest goes next jumps to, for one core's block
/// table at `entries` and the code memory at `code`: w0 the key (the address with the Thumb
/// state in bit 0), w21 the cycles the chain has spent, x19 and x20 the CPU and the bus (a
/// block's, still). When the time is not up and the table has a block for the key that Rust has
/// looked at since the last write to a watched page, it jumps to that block's second entry (past
/// the prologue); otherwise it hands the key back to the scheduler as the PC, with the cycles.
pub fn chain_stub(entries: usize, code: usize, _arm9: bool) -> Vec<u32> {
    let mut e = Emitter::default();
    e.ldr(X, 1, BUS, 0); // the Hardware, which starts with the chain's cells
    e.ldr(W, 2, 1, offset_of!(Chain, deadline) as i32);
    e.cmp(W, EXTRA, 2);
    let out_of_time = e.b(HCond::Hs);
    // The slot: the same hash as `Jit::run`'s, of the address.
    e.lsr(W, 2, 0, 1);
    e.alu_shifted(Op::Eor, W, 2, 2, 0, Shift::Lsr(17));
    e.alu_imm(Op::And, W, 2, 2, 0xffff);
    e.mov_imm(X, 3, entries as u64);
    e.alu_shifted(Op::Add, X, 3, 3, 2, Shift::Lsl(5));
    e.ldr(W, 2, 3, offset_of!(Entry, key) as i32);
    e.cmp(W, 2, 0);
    let unknown = e.b(HCond::Ne);
    e.ldr(W, 2, 3, offset_of!(Entry, chain) as i32);
    e.ldr(W, 4, 1, offset_of!(Chain, stamp) as i32);
    e.cmp(W, 2, 4);
    let stale = e.b(HCond::Ne);
    e.ldr(W, 2, 3, offset_of!(Entry, code) as i32);
    let none = e.cbz(false, W, 2);
    // Block `code - 1` words in is at code + 4 * (code - 1); its second entry is six words on.
    e.mov_imm(X, 4, (code + 20) as u64);
    e.alu_shifted(Op::Add, X, 4, 4, 2, Shift::Lsl(2));
    e.br(4);
    for branch in [out_of_time, unknown, stale, none] {
        e.patch_here(branch);
    }
    e.alu_imm(Op::And, W, 1, 0, 0xffff_fffe);
    e.str(W, 1, CPU, reg_offset(15));
    e.mov(W, 0, EXTRA);
    e.ldp(EXTRA, SAVED, a::SP, 32, false);
    e.ldp(CPU, BUS, a::SP, 16, false);
    e.ldp(29, 30, a::SP, 48, true);
    e.ret();
    e.code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helpers() -> Helpers {
        Helpers {
            ld8: 0x1000,
            ld8s: 0x1004,
            ld16: [0x1008, 0x100c],
            ld16s: [0x1010, 0x1014],
            ld32: 0x1018,
            st8: 0x101c,
            st16: 0x1020,
            st32: 0x1024,
            interp: 0x1028,
            block: 0x102c,
            psr: 0x1030,
            read_pages: 0,
            stub: 0,
            write_pages: 0,
            chain_loops: false,
        }
    }

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
    fn halves(hs: &[u16]) -> Vec<u8> {
        hs.iter().flat_map(|h| h.to_le_bytes()).collect()
    }
    fn run(source: &[u8], thumb: bool, arm9: bool) -> Translation {
        translate(source, 0x0200_0000, thumb, arm9, &helpers(), 8, Vec::new())
    }

    /// The emitter's output decodes to what the hardware expects: a spot check of the
    /// instructions every block begins and ends with.
    #[test]
    fn a_block_begins_with_its_frame_and_ends_with_a_return() {
        let t = run(&bytes(&[0xe1a0_0000, 0xea00_0000]), false, true);
        assert_eq!(t.words[0], 0xa9bd_7bfd, "stp x29, x30, [sp, #-48]!");
        assert_eq!(t.words[1], 0xa901_53f3, "stp x19, x20, [sp, #16]");
        assert_eq!(t.words[2], 0xa902_5bf5, "stp x21, x22, [sp, #32]");
        assert_eq!(*t.words.last().unwrap(), 0xd65f_03c0, "ret");
    }

    #[test]
    fn instructions_cycles_and_bytes_are_counted_as_the_interpreter_does() {
        // mov r0, r0; b (two cycles taken): a block of two instructions, 8 bytes, 4 cycles.
        let t = run(&bytes(&[0xe1a0_0000, 0xea00_0000]), false, true);
        assert_eq!((t.bytes, t.instructions, t.max_cycles), (8, 2, 4));
        // A load adds its access and an internal cycle.
        let t = run(&bytes(&[0xe591_0000, 0xea00_0000]), false, true);
        assert_eq!((t.instructions, t.max_cycles), (2, 1 + 2 + 3));
        // A condition that fails still costs the instruction's own cycle; the rest is dynamic.
        let t = run(&bytes(&[0x1591_0000, 0xea00_0000]), false, true);
        assert_eq!(t.max_cycles, 1 + 2 + 3);
    }

    #[test]
    fn a_thumb_bl_and_blx_cost_what_their_two_halves_cost_the_interpreter() {
        let t = run(&halves(&[0xf000, 0xf802]), true, true);
        assert_eq!((t.bytes, t.max_cycles), (4, 4));
        let t = run(&halves(&[0xf000, 0xe802]), true, true);
        assert_eq!((t.bytes, t.instructions, t.max_cycles), (4, 2, 4));
        assert!(run(&halves(&[0xf000, 0xe802]), true, false).words.is_empty(), "no BLX on the ARM7");
    }

    #[test]
    fn what_a64_has_no_form_of_goes_to_the_interpreter() {
        // mov r0, r1, lsl r2 (a shift by a register) and mov r0, r1, rrx.
        for op in [0xe1a0_0211u32, 0xe1a0_0061] {
            let t = run(&bytes(&[op, 0xea00_0000]), false, true);
            assert_eq!(t.instructions, 2, "{op:08x}");
            assert!(t.stores, "{op:08x} goes through the interpreter, which may write");
        }
    }

    #[test]
    fn loads_of_r15_and_exception_returns_end_the_block_in_the_interpreter() {
        for op in [0xe49d_f004u32, 0xe25e_f004] {
            let t = run(&bytes(&[0xe1a0_0000, op, 0xe1a0_0000]), false, true);
            assert_eq!((t.bytes, t.instructions), (8, 2), "{op:08x}");
        }
    }

    #[test]
    fn block_transfers_keep_the_interpreters_cycles() {
        let mut tables = helpers();
        tables.read_pages = 1;
        tables.write_pages = 1;
        // push {r4, lr}; pop {r4, pc}.
        let t = run(&halves(&[0xb510, 0xbd10]), true, true);
        assert_eq!((t.bytes, t.instructions), (4, 2));
        let t = translate(&halves(&[0xb510, 0xbd10]), 0x0200_0000, true, true, &tables, 8, Vec::new());
        assert_eq!(t.max_cycles, 3 + 6, "1 + 2 stores, then 1 + 2 loads + 1 + a jump's 2");
        assert!(t.stores);
    }
}
