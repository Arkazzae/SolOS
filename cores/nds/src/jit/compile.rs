//! Translation of DS guest code (ARM and Thumb) into host ARM (A32) code.
//!
//! A block is a run of guest instructions up to a branch, a length limit or
//! the first instruction the translator leaves to the interpreter. Both the
//! ARM7TDMI's and the ARM946E-S's A32 and Thumb map almost one for one onto
//! the host's A32, which is what makes this cheap: a data-processing
//! instruction is emitted as the host instruction with the same condition,
//! operation, shifter and flag effects, its guest registers swapped for host
//! scratch registers that were loaded from, and are stored back to, the CPU
//! state. The guest's flags live in the host's CPSR while a block runs.
//!
//! Host registers: r4 the `Cpu`, r5 the bus (for helper calls), r6-r9 operand
//! scratch (Rn, Rm, Rs, Rd), r10 the flags while a helper runs, r11 the
//! cycles the conditional instructions that ran added, r0-r3 and r12 temporary
//! (r0 returns the block's cycles).
//!
//! The cycles are the interpreter's: one for each instruction, one for each
//! memory access, one more for a load's internal cycle and for a shift by a
//! register, two for a taken branch. Instructions that run on a condition add
//! theirs to r11 under that condition, so a block costs what stepping it
//! would have.

// On a host that cannot run translated code only the tests use this.
#![cfg_attr(not(target_arch = "arm"), allow(dead_code))]

use super::Entry;
use super::arm::{Cond, Emitter, Op, R0, R1, R2, R3, Reg, Shift};
use super::decode::*;
use crate::cpu::Cpu;
use crate::hardware::Chain;
use std::mem::offset_of;

const CPU: Reg = 4;
const BUS: Reg = 5;
const A: Reg = 6;
const B: Reg = 7;
const S: Reg = 8;
const D: Reg = 9;
const SAVED: Reg = 10;
const EXTRA: Reg = 11;
const CALL: Reg = 12;
/// The chain stub already has the Hardware in r1. The first entry sets
/// up the stack, r4, r5, r11 and r1 in these five words.
const CHAIN_ENTRY: usize = 5;


/// A load or store that left its fast path: the branches that lead here, where to go back to,
/// and what it calls.
struct Cold {
    branches: [Option<usize>; 3],
    back: usize,
    call: ColdCall,
}

enum ColdCall {
    /// A memory helper for one access.
    Helper { address: Reg, store: bool, helper: usize },
    /// The whole instruction in the interpreter; `exit` when it ends the block, with the
    /// cycles the block has spent before it. `counted` is the one cycle the block already
    /// counted for the instruction, which the interpreter's own cycles include.
    Interpret { opcode: u32, address: u32, exit: Option<u32>, counted: bool, block: bool },
}


fn reg_offset(n: u32) -> i32 {
    (offset_of!(Cpu, r) + 4 * n as usize) as i32
}

fn cpsr_offset() -> i32 {
    offset_of!(Cpu, cpsr) as i32
}

fn cond_from(n: u32) -> Option<Cond> {
    Some(match n {
        0 => Cond::Eq,
        1 => Cond::Ne,
        2 => Cond::Hs,
        3 => Cond::Lo,
        4 => Cond::Mi,
        5 => Cond::Pl,
        6 => Cond::Vs,
        7 => Cond::Vc,
        8 => Cond::Hi,
        9 => Cond::Ls,
        10 => Cond::Ge,
        11 => Cond::Lt,
        12 => Cond::Gt,
        13 => Cond::Le,
        14 => Cond::Al,
        _ => return None,
    })
}

fn invert(c: Cond) -> Cond {
    cond_from(c as u32 ^ 1).expect("only conditions that can fail are inverted")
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
    /// Whether the guest flags in the host's CPSR may differ from the CPU state.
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
    /// The preceding unconditional instruction still has this guest
    /// register's value in a host register, in addition to Cpu::r.
    result: Option<(u32, Reg)>,
}

impl Gen<'_> {
    fn load_guest(&mut self, host: Reg, n: u32, pc_read: u32) {
        if n == 15 {
            self.e.mov_imm(host, pc_read);
        } else {
            self.e.ldr(host, CPU, reg_offset(n));
        }
    }

    fn store_guest(&mut self, cond: Cond, host: Reg, n: u32) {
        self.e.str_cond(cond, host, CPU, reg_offset(n));
    }

    /// Cycles an instruction adds besides its own one: under its condition.
    fn extra(&mut self, cond: Cond, n: u32) {
        if n == 0 {
            return;
        }
        self.dynamic += n;
        if cond == Cond::Al {
            self.dynamic -= n;
            self.cycles += n;
        } else {
            self.e.alu_imm(cond, Op::Add, false, EXTRA, EXTRA, n);
        }
    }

    fn prologue(&mut self) {
        self.e.push(0x5ff0); // r4-r12, lr: ten words keep the stack 8-aligned
        self.e.mov(CPU, R0);
        self.e.mov(BUS, R1);
        self.e.mov_imm(EXTRA, 0);
        self.e.ldr(R1, BUS, 0); // the bus's Hardware, which starts with the chain's cells
        debug_assert_eq!(self.e.here(), CHAIN_ENTRY);
        // A chained block enters here with r11 already counting elapsed cycles.
        self.e.str(EXTRA, R1, offset_of!(Chain, spent) as i32);
        // Filled in for writers, removed altogether for read-only blocks.
        self.e.emit(0);
        self.e.emit(0);
        self.e.ldr(R0, CPU, cpsr_offset());
        self.e.emit(0xe128_f000); // msr cpsr_f, r0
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

    /// Leaves for the block with `key` (the address, the Thumb state in bit 0), through the chain
    /// code, which goes on if that block is known and the chain's time is not up. Flags are in
    /// the CPU state; `key` is in r0 already.
    fn chain_to(&mut self, cycles: u32) {
        if !self.e.alu_imm(Cond::Al, Op::Add, false, EXTRA, EXTRA, cycles) {
            self.e.mov_imm(R1, cycles);
            self.e.alu(Op::Add, EXTRA, EXTRA, R1);
        }
        self.e.mov_imm(CALL, self.helpers.stub as u32);
        self.e.bx(CALL);
    }

    fn call(&mut self, cond: Cond, helper: usize) {
        self.e.mov_imm(CALL, helper as u32);
        self.e.emit(0xe10f_0000 | SAVED << 12); // mrs r10, cpsr
        self.e.emit((cond as u32) << 28 | 0x012f_ff30 | CALL); // blx<cond> r12
        self.e.emit(0xe128_f000 | SAVED); // msr cpsr_f, r10
    }

    /// Put the guest CPSR in r0. Only NZCVQ come from the host, so insert
    /// the low 27 bits from the CPU state in one BFI.
    fn merged_cpsr(&mut self) {
        self.e.emit(0xe10f_0000); // mrs r0, cpsr
        self.e.ldr(R1, CPU, cpsr_offset());
        self.e.emit(0xe7da_0011); // bfi r0, r1, #0, #27
    }

    fn write_back_flags(&mut self) {
        if !self.dirty {
            return;
        }
        self.merged_cpsr();
        self.e.str(R0, CPU, cpsr_offset());
    }

    fn finish(&mut self, cycles: u32) {
        self.e.mov_imm(R0, cycles);
        self.e.alu(Op::Add, R0, R0, EXTRA);
        self.e.pop(0x9ff0); // r4-r12, pc
    }

    /// Leaves for guest address `target` (which a branch just computed) having spent `cycles`.
    fn exit_to(&mut self, target: u32, cycles: u32) {
        self.note_exit(cycles);
        if self.helpers.stub != 0 && !self.turns_back(target) {
            self.write_back_flags();
            self.e.mov_imm(R0, target | u32::from(self.thumb));
            self.chain_to(cycles);
            return;
        }
        self.e.mov_imm(R1, target);
        self.e.str(R1, CPU, reg_offset(15));
        self.write_back_flags();
        self.finish(cycles);
    }

    /// Leaves for the guest address in host register `reg`, its low bits cleared.
    fn exit_reg(&mut self, reg: Reg, mask: u32, cycles: u32) {
        self.note_exit(cycles);
        self.e.alu_imm(Cond::Al, Op::Bic, false, reg, reg, mask);
        if self.helpers.stub != 0 {
            self.write_back_flags();
            self.chain_indirect(|g| {
                if g.thumb {
                    g.e.alu_imm(Cond::Al, Op::Orr, false, R0, reg, 1);
                } else {
                    g.e.mov(R0, reg);
                }
            }, cycles);
            return;
        }
        self.e.str(reg, CPU, reg_offset(15));
        self.write_back_flags();
        self.finish(cycles);
    }

    /// The chain exit for a target held in a register that is only known when the block runs:
    /// `key` puts the key in r0. (Such a jump is a return or a table jump, not a loop for the
    /// scheduler to watch, so it never turns back to it.)
    fn chain_indirect(&mut self, key: impl FnOnce(&mut Self), cycles: u32) {
        key(self);
        self.chain_to(cycles);
    }

    fn data_processing(&mut self, word: u32, cond: Cond, pc_read: u32) -> Option<bool> {
        let opcode = word >> 21 & 15;
        let (rn, rd) = (word >> 16 & 15, word >> 12 & 15);
        let immediate = word & 1 << 25 != 0;
        let by_register = !immediate && word & 0x10 != 0;
        let sets = word & 1 << 20 != 0;
        let compare = (8..12).contains(&opcode);
        let uses_rn = opcode != 13 && opcode != 15;
        let writes = !compare;
        if writes && rd == 15 && (sets || cond != Cond::Al) {
            return None;
        }
        if by_register && (word >> 8 & 15 == 15) {
            return None;
        }
        // A conditional instruction that sets the flags may change what its own condition reads: the
        // store of its result and its extra cycle would then test the new flags. The condition is
        // tested once, in front, and the rest of the instruction is jumped over when it fails.
        let unconditional = cond == Cond::Al;
        let guard = (sets && !unconditional && (writes || by_register)).then(|| self.e.b(invert(cond)));
        let cond = if guard.is_some() { Cond::Al } else { cond };
        // Reading r15 with a shift by register sees a word more.
        let pc_for = |n: u32| if by_register && n == 15 { pc_read.wrapping_add(4) } else { pc_read };
        // D and r0 survive all three operand loads. Even a register-shifted
        // instruction reads every operand before writing its result.
        let result = self.result.take();
        if unconditional && writes && let Some((guest, cached)) = result && guest == rd {
            // This ALU instruction always overwrites the preceding result.
            // It takes that value directly, so the intervening STR is dead.
            let store = 0xe580_0000 | CPU << 16 | cached << 12 | reg_offset(rd) as u32;
            if self.e.code.last() == Some(&store) {
                self.e.code.pop();
            }
        }
        let mut operand_reg = |host, n| {
            if let Some((guest, cached)) = result && guest == n {
                return cached;
            }
            self.load_guest(host, n, pc_for(n));
            host
        };
        let rn_host = if uses_rn { operand_reg(A, rn) } else { 0 };
        let mut operand = word & 0xfff;
        if !immediate {
            let rm = word & 15;
            let rm_host = operand_reg(B, rm);
            operand = (word & 0xff0) | rm_host;
            if by_register {
                let rs_host = operand_reg(S, word >> 8 & 15);
                operand = rs_host << 8 | (word & 0xf0) | rm_host;
            }
        }
        let rd_host = if writes { D } else { 0 };
        let host_cond = if writes && rd == 15 { Cond::Al } else { cond };
        self.e.emit(
            (host_cond as u32) << 28 | (word & 0x03f0_0000) | rn_host << 16 | rd_host << 12 | operand,
        );
        if sets {
            self.dirty = true;
        }
        if guard.is_some() {
            // Only taken when the condition held: the cycle is counted as a dynamic one.
            if by_register {
                self.dynamic += 1;
                self.e.alu_imm(Cond::Al, Op::Add, false, EXTRA, EXTRA, 1);
            }
        } else {
            self.extra(cond, u32::from(by_register));
        }
        if !writes {
            if let Some(branch) = guard {
                self.e.patch_here(branch);
            }
            return Some(false);
        }
        if rd == 15 {
            // A branch: r15 gets the result, cleared to the instruction set's alignment.
            let mask = if self.thumb { 1 } else { 3 };
            let cycles = self.cycles + 2;
            self.exit_reg(D, mask, cycles);
            return Some(true);
        }
        self.store_guest(cond, D, rd);
        self.result = unconditional.then_some((rd, D));
        if let Some(branch) = guard {
            self.e.patch_here(branch);
        }
        Some(false)
    }

    fn memory(&mut self, m: Mem, cond: Cond, pc_read: u32) -> Option<bool> {
        let result = self.result.take();
        self.stores |= !m.load;
        let pages = if m.load { self.helpers.read_pages } else { self.helpers.write_pages };
        // Under a condition the host tests it once, in front, and jumps over the access when it
        // fails (the fast path keeps the flags as they are); a skipped instruction has cost its one
        // cycle already.
        let guard = (cond != Cond::Al && pages != 0).then(|| self.e.b(invert(cond)));
        let cond = if guard.is_some() { Cond::Al } else { cond };
        self.load_guest(A, m.rn, pc_read);
        // B: the address the base moves to.
        let zero = matches!(m.offset, Offset::Imm(0));
        match m.offset {
            Offset::Imm(0) => {}
            Offset::Imm(n) => {
                let op = if m.up { Op::Add } else { Op::Sub };
                if !self.e.alu_imm(Cond::Al, op, false, B, A, n) {
                    self.e.mov_imm(S, n);
                    self.e.alu(op, B, A, S);
                }
            }
            Offset::Reg { rm, shift } => {
                self.load_guest(S, rm, pc_read);
                let op = if m.up { 4 } else { 2 };
                self.e.emit(0xe000_0000 | op << 21 | A << 16 | B << 12 | shift | S);
            }
        }
        let address = if m.pre && !zero { B } else { A };
        if !m.load {
            match result {
                Some((rd, D)) if rd == m.rd => {}
                Some((rd, R0)) if rd == m.rd => self.e.mov(D, R0),
                _ => self.load_guest(D, m.rd, pc_read.wrapping_add(4)),
            }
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
        if cond == Cond::Al && pages != 0 {
            self.fast_access(&m, address, helper, pages);
        } else {
            self.e.mov(R0, BUS);
            self.e.mov(R1, address);
            if !m.load {
                self.e.mov(R2, D);
            }
            self.call(cond, helper);
        }
        if m.writeback && !zero {
            self.store_guest(cond, B, m.rn);
        }
        if m.load {
            self.store_guest(cond, R0, m.rd);
            if guard.is_none() && cond == Cond::Al {
                self.result = Some((m.rd, R0));
            }
        }
        // A load adds its access and an internal cycle, a store its access.
        let extra = if m.load { 2 } else { 1 };
        match guard {
            Some(branch) => {
                self.dynamic += extra;
                self.e.alu_imm(Cond::Al, Op::Add, false, EXTRA, EXTRA, extra);
                self.e.patch_here(branch);
            }
            None => self.extra(cond, extra),
        }
        Some(false)
    }

    /// The 0x4000 entries cover 64 MiB. The six high bits and up to two
    /// alignment bits fit together in one rotated A32 immediate.
    fn check_address(&mut self, address: Reg, size: u32) -> usize {
        let mask = 0xfc00_0000 | (size - 1);
        assert!(self.e.alu_imm(Cond::Al, Op::Tst, true, 0, address, mask));
        self.e.b(Cond::Ne)
    }

    /// An access to RAM straight through the page table `pages`; anything else (no RAM behind
    /// the page, an address past the table or not aligned) goes to a
    /// helper call after the block's last exit. A load leaves its value in r0.
    fn fast_access(&mut self, m: &Mem, address: Reg, helper: usize, pages: usize) {
        self.e.emit(0xe10f_0000 | SAVED << 12); // mrs r10, cpsr
        let invalid = self.check_address(address, m.size);
        self.e.alu_shifted(Cond::Al, Op::Mov, false, CALL, 0, address, Shift::Lsr(12));
        self.e.mov_imm(R3, pages as u32);
        self.e.ldr_lsl(CALL, R3, CALL, 2);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, CALL, 0);
        let unmapped = self.e.b(Cond::Eq);
        self.e.ubfx(R3, address, 0, 12);
        match (m.load, m.size, m.signed) {
            (true, 4, _) => self.e.ldr_reg(R0, CALL, R3),
            (true, 2, false) => self.e.ldrh_reg(R0, CALL, R3),
            (true, 2, true) => self.e.ldrsh_reg(R0, CALL, R3),
            (true, _, false) => self.e.ldrb_reg(R0, CALL, R3),
            (true, _, true) => self.e.ldrsb_reg(R0, CALL, R3),
            (false, 4, _) => self.e.str_reg(D, CALL, R3),
            (false, 2, _) => self.e.strh_reg(D, CALL, R3),
            (false, _, _) => self.e.strb_reg(D, CALL, R3),
        }
        let back = self.e.here();
        self.e.emit(0xe128_f000 | SAVED); // msr cpsr_f, r10
        let call = ColdCall::Helper { address, store: !m.load, helper };
        self.cold.push(Cold { branches: [Some(invalid), Some(unmapped), None], back, call });
    }

    /// A block transfer straight through the page table when it is aligned and inside one page
    /// of RAM; otherwise (and for what is not worth the code: a condition, the ARM7, r15 stored
    /// or the base stored) the interpreter runs it. Registers and cycles as the interpreter's.
    fn transfer(&mut self, t: &Transfer, d: &Decoded) -> Option<bool> {
        let cond = cond_from(d.cond)?;
        self.stores |= !t.load;
        let address = d.pc_read.wrapping_sub(if self.thumb { 4 } else { 8 });
        let ends = t.load && t.list & 1 << 15 != 0;
        let pages = if t.load { self.helpers.read_pages } else { self.helpers.write_pages };
        // (The ARM7's LDM of the pc stays in the interpreter: it does not change the instruction set.)
        let native = (self.arm9 || !ends)
            && pages != 0
            && t.list != 0
            && t.rn != 15
            && (t.load || t.list & (1 << 15 | 1 << t.rn) == 0);
        if !native {
            return self.interpret(t.opcode, address, ends);
        }
        if ends {
            // The exit (and the interpreter, should it take over) wants them in the CPU.
            self.write_back_flags();
            self.dirty = false;
        }
        // Under a condition the host tests it once, in front, and jumps over the transfer when it
        // fails (the flags are the guest's, and nothing before this changed them). A skipped
        // instruction costs its one cycle, counted here; the rest comes only when it runs, and the
        // interpreter (which would test the condition on flags the CPU state may not have) runs
        // the instruction as an unconditional one.
        let guard = (cond != Cond::Al).then(|| self.e.b(invert(cond)));
        let counted = guard.is_some();
        if counted {
            self.cycles += 1;
        }
        let opcode = if counted { t.opcode & 0x0fff_ffff | 0xe000_0000 } else { t.opcode };
        let count = t.list.count_ones();
        let bytes = 4 * count;
        self.load_guest(A, t.rn, d.pc_read);
        self.e.alu_imm(Cond::Al, if t.up { Op::Add } else { Op::Sub }, false, B, A, bytes);
        // S: the lowest address, whichever way the base moves.
        match (t.pre, t.up) {
            (false, true) => self.e.mov(S, A),
            (true, true) => {
                self.e.alu_imm(Cond::Al, Op::Add, false, S, A, 4);
            }
            (false, false) => {
                self.e.alu_imm(Cond::Al, Op::Add, false, S, B, 4);
            }
            (true, false) => self.e.mov(S, B),
        }
        self.e.emit(0xe10f_0000 | SAVED << 12); // mrs r10, cpsr
        let invalid = self.check_address(S, 4);
        // The first and the last byte in one page.
        self.e.alu_imm(Cond::Al, Op::Add, false, CALL, S, bytes - 1);
        self.e.alu(Op::Eor, CALL, CALL, S);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, CALL, 0x1000);
        let crossing = self.e.b(Cond::Hs);
        self.e.alu_shifted(Cond::Al, Op::Mov, false, CALL, 0, S, Shift::Lsr(12));
        self.e.mov_imm(R3, pages as u32);
        self.e.ldr_lsl(CALL, R3, CALL, 2);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, CALL, 0);
        let unmapped = self.e.b(Cond::Eq);
        self.e.ubfx(R3, S, 0, 12);
        self.e.alu(Op::Add, CALL, CALL, R3);
        if t.load && t.writeback {
            // First: a base in the list ends up with what was loaded.
            self.e.str(B, CPU, reg_offset(t.rn));
        }
        for (i, n) in (0..16).filter(|n| t.list & 1 << n != 0).enumerate() {
            let at = 4 * i as i32;
            match (t.load, n) {
                (true, 15) => self.e.ldr(R2, CALL, at),
                (true, _) => {
                    self.e.ldr(R0, CALL, at);
                    self.e.str(R0, CPU, reg_offset(n));
                }
                (false, _) => {
                    self.e.ldr(R0, CPU, reg_offset(n));
                    self.e.str(R0, CALL, at);
                }
            }
        }
        if !t.load && t.writeback {
            self.e.str(B, CPU, reg_offset(t.rn));
        }
        // One cycle (unless counted already), one for each access and, for a load, an internal one.
        let cycles = u32::from(!counted) + count + u32::from(t.load);
        self.dynamic += cycles;
        self.e.alu_imm(Cond::Al, Op::Add, false, EXTRA, EXTRA, cycles);
        let branches = [Some(invalid), Some(crossing), Some(unmapped)];
        if ends {
            let exit = Some(self.cycles - u32::from(counted));
            let call = ColdCall::Interpret { opcode, address, exit, counted, block: false };
            self.cold.push(Cold { branches, back: 0, call });
            return self.exchange(None, guard);
        }
        let back = self.e.here();
        self.e.emit(0xe128_f000 | SAVED); // msr cpsr_f, r10
        // (Thumb's PUSH, POP, LDMIA and STMIA keep the interpreter: their opcodes are not ARM's.)
        let call = ColdCall::Interpret { opcode, address, exit: None, counted, block: !self.thumb };
        self.cold.push(Cold { branches, back, call });
        if let Some(branch) = guard {
            self.e.patch_here(branch);
        }
        Some(false)
    }

    /// The helper calls of the accesses that left their fast paths.
    fn finish_cold(&mut self) {
        for cold in std::mem::take(&mut self.cold) {
            for branch in cold.branches.into_iter().flatten() {
                self.e.patch_here(branch);
            }
            match cold.call {
                ColdCall::Helper { address, store, helper } => {
                    self.e.mov(R0, BUS);
                    self.e.mov(R1, address);
                    if store {
                        self.e.mov(R2, D);
                    }
                    self.e.mov_imm(CALL, helper as u32);
                    self.e.emit(0xe12f_ff30 | CALL); // blx r12
                }
                ColdCall::Interpret { opcode, address, exit, counted, block } => {
                    self.e.mov(R0, CPU);
                    self.e.mov(R1, BUS);
                    self.e.mov_imm(R2, opcode);
                    self.e.mov_imm(R3, address | u32::from(self.thumb));
                    self.e.mov_imm(CALL, if block { self.helpers.block } else { self.helpers.interp } as u32);
                    self.e.emit(0xe12f_ff30 | CALL); // blx r12
                    self.e.alu(Op::Add, EXTRA, EXTRA, R0);
                    if let Some(cycles) = exit {
                        self.finish(cycles);
                        continue;
                    }
                    if counted {
                        self.e.alu_imm(Cond::Al, Op::Sub, false, EXTRA, EXTRA, 1);
                    }
                }
            }
            let back = self.e.b(Cond::Al);
            self.e.patch(back, cold.back);
        }
    }

    fn branch_register(&mut self, rm: u32, link: Option<u32>, cond: Cond, pc_read: u32) -> Option<bool> {
        let guard = (cond != Cond::Al).then(|| self.e.b(invert(cond)));
        self.load_guest(R2, rm, pc_read);
        self.exchange(link, guard)
    }

    /// Leaves for the address in r2, whose bit 0 picks the instruction set, the link register
    /// first set to `link`; what follows `guard` goes on.
    fn exchange(&mut self, link: Option<u32>, guard: Option<usize>) -> Option<bool> {
        if let Some(lr) = link {
            self.e.mov_imm(R1, lr);
            self.e.str(R1, CPU, reg_offset(14));
        }
        if self.dirty {
            self.merged_cpsr();
        } else {
            self.e.ldr(R0, CPU, cpsr_offset());
        }
        // Copy the target's bit 0 directly into T before storing the CPSR.
        self.e.emit(0xe7c5_0292); // bfi r0, r2, #5, #1
        self.e.str(R0, CPU, cpsr_offset());
        self.e.alu_imm(Cond::Al, Op::Tst, true, 0, R2, 1);
        let cycles = self.cycles + 2;
        self.note_exit(cycles);
        if self.helpers.stub != 0 {
            // A Thumb target already has the state bit of the chain key.
            self.chain_indirect(|g| {
                g.e.alu_cond(Cond::Ne, Op::Mov, R0, 0, R2);
                g.e.alu_imm(Cond::Eq, Op::Bic, false, R0, R2, 3);
            }, cycles);
        } else {
            self.e.alu_imm(Cond::Ne, Op::Bic, false, R2, R2, 1);
            self.e.alu_imm(Cond::Eq, Op::Bic, false, R2, R2, 3);
            self.e.str(R2, CPU, reg_offset(15));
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

    fn note_exit(&mut self, cycles: u32) {
        self.longest = self.longest.max(cycles + self.dynamic);
    }

    /// Translates one instruction; `Some(true)` when the block ends there, `None` when the
    /// translator leaves it to the interpreter (nothing of it is kept).
    /// The interpreter runs `opcode` (its own cycles, condition and all); the guest flags go to the
    /// CPU first and come back after.
    fn interpret(&mut self, opcode: u32, address: u32, ends: bool) -> Option<bool> {
        self.interpret_with(opcode, address, ends, self.helpers.interp)
    }

    /// The same through `helper`, which takes the interpreter's arguments.
    fn interpret_with(&mut self, opcode: u32, address: u32, ends: bool, helper: usize) -> Option<bool> {
        self.stores = true;
        self.write_back_flags();
        self.dirty = false;
        self.e.mov(R0, CPU);
        self.e.mov(R1, BUS);
        self.e.mov_imm(R2, opcode);
        self.e.mov_imm(R3, address | u32::from(self.thumb));
        self.e.mov_imm(CALL, helper as u32);
        self.e.emit(0xe12f_ff30 | CALL); // blx r12
        self.e.alu(Op::Add, EXTRA, EXTRA, R0);
        // A worst case for the budget: a block transfer of all sixteen registers.
        self.dynamic += 24;
        if ends {
            self.note_exit(self.cycles);
            self.finish(self.cycles);
            return Some(true);
        }
        self.e.ldr(R1, CPU, cpsr_offset());
        self.e.emit(0xe128_f000 | R1); // msr cpsr_f, r1
        Some(false)
    }

    /// MRS of the CPSR, and MSR of its control byte from a register (what the SDK's interrupt
    /// disable and restore are made of), without a call into the interpreter. Whether it did.
    fn status(&mut self, opcode: u32, address: u32) -> bool {
        let rd = opcode >> 12 & 15;
        if opcode & 0x0fff_0fff == 0x010f_0000 && rd != 15 {
            // The flags are the host's; the rest of the CPSR is the CPU state's.
            self.cycles += 1;
            self.merged_cpsr();
            self.store_guest(Cond::Al, R0, rd);
            return true;
        }
        let rm = opcode & 15;
        if opcode & 0x0fff_fff0 == 0x0121_f000 && rm != 15 {
            // Only when the mode stays what it is (and is not user mode, which may not write the
            // control byte): then the T bit apart, the byte is the register's.
            self.cycles += 1;
            self.e.emit(0xe10f_0000 | SAVED << 12); // mrs r10, cpsr
            self.e.ldr(R0, CPU, cpsr_offset());
            self.e.ldr(R1, CPU, reg_offset(rm));
            self.e.alu_imm(Cond::Al, Op::And, false, R2, R0, 0x1f);
            self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R2, 0x10);
            let user = self.e.b(Cond::Eq);
            self.e.alu_imm(Cond::Al, Op::Orr, false, R3, R1, 0x10);
            self.e.alu(Op::Eor, R3, R3, R0);
            self.e.alu_imm(Cond::Al, Op::Tst, true, 0, R3, 0x1f);
            let switch = self.e.b(Cond::Ne);
            self.e.alu_imm(Cond::Al, Op::Bic, false, R2, R0, 0xdf);
            self.e.alu_imm(Cond::Al, Op::And, false, R1, R1, 0xdf);
            self.e.alu(Op::Orr, R2, R2, R1);
            self.e.alu_imm(Cond::Al, Op::Orr, false, R2, R2, 0x10);
            self.e.str(R2, CPU, cpsr_offset());
            // An interrupt the scheduler would deliver now must not wait for the blocks after this
            // one: when interrupts were off and are on. (Disabling them, or leaving them as they
            // were, lets nothing in that was not let in before.)
            self.e.alu_imm(Cond::Al, Op::And, false, R3, R0, 0x80);
            self.e.alu(Op::Bic, R3, R3, R2);
            self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R3, 0);
            let unchanged = self.e.b(Cond::Eq);
            self.e.ldr(R1, BUS, 0);
            self.e.mov_imm(R2, 0);
            self.e.str(R2, R1, offset_of!(Chain, deadline) as i32);
            self.e.patch_here(unchanged);
            let back = self.e.here();
            self.e.emit(0xe128_f000 | SAVED); // msr cpsr_f, r10
            let call = ColdCall::Interpret { opcode, address, exit: None, counted: true, block: false };
            self.cold.push(Cold { branches: [Some(user), Some(switch), None], back, call });
            self.dynamic += 1;
            return true;
        }
        false
    }

    /// The cycles of a multiply by the register `rs`: 1 to 4 for how many of its bytes matter (a
    /// negative number counts as its complement), added to r11, and `extra` more. No flag is touched.
    fn multiply_cycles(&mut self, rs: Reg, extra: u32) {
        self.dynamic += 4 + extra;
        self.e.alu_shifted(Cond::Al, Op::Eor, false, R0, rs, rs, Shift::Asr(31));
        self.e.emit(0xe16f_0f10); // clz r0, r0
        self.e.alu_shifted(Cond::Al, Op::Mov, false, R1, 0, R0, Shift::Lsr(3));
        // 4 - min(3, clz / 8), as x - x / 4 for x = 0..4.
        self.e.alu_shifted(Cond::Al, Op::Sub, false, R0, R1, R1, Shift::Lsr(2));
        self.e.alu_imm(Cond::Al, Op::Rsb, false, R0, R0, 4 + extra);
        self.e.alu(Op::Add, EXTRA, EXTRA, R0);
    }

    /// MUL and MLA (the flags only for MULS), CLZ, and Thumb's MUL, in the block. Whether it did.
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
            self.e.emit(0xe010_0090 | D << 16 | S << 8 | B); // muls D, B, S
            self.dirty = true;
            self.store_guest(Cond::Al, D, rd);
            return true;
        }
        let (rd, rn, rs, rm) = (opcode >> 16 & 15, opcode >> 12 & 15, opcode >> 8 & 15, opcode & 15);
        if opcode & 0x0fff_0ff0 == 0x016f_0f10 && self.arm9 && rn != 15 && rm != 15 {
            // CLZ rn, rm (its fields are in the usual places of another format).
            self.cycles += 1;
            self.load_guest(B, rm, pc_read);
            self.e.emit(0xe16f_0f10 | D << 12 | B);
            self.store_guest(Cond::Al, D, rn);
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
        if accumulate {
            self.load_guest(A, rn, pc_read);
        }
        let ra = if accumulate { A } else { 0 };
        self.e.emit(0xe000_0090 | u32::from(accumulate) << 21 | u32::from(sets) << 20 | D << 16 | ra << 12 | S << 8 | B);
        self.dirty |= sets;
        self.store_guest(Cond::Al, D, rd);
        true
    }

    fn translate_one(&mut self, d: &Decoded) -> Option<bool> {
        if !matches!(d.insn, Insn::Dp(_) | Insn::Mem(_)) {
            self.result = None;
        }
        if let Insn::Interp { opcode, ends } = d.insn {
            let address = d.pc_read.wrapping_sub(if self.thumb { 4 } else { 8 });
            if !ends && !self.thumb && d.cond == AL && self.status(opcode, address) {
                return Some(false);
            }
            if !ends && d.cond == AL && self.multiply(opcode, d.pc_read) {
                return Some(false);
            }
            // The status registers that are not the block's own: a small helper, not the interpreter.
            if !ends && !self.thumb && d.cond == AL && (opcode & 0x0fbf_0fff == 0x010f_0000 || opcode & 0x0fb0_fff0 == 0x0120_f000 || opcode & 0x0fb0_f000 == 0x0320_f000) {
                return self.interpret_with(opcode, address, false, self.helpers.psr);
            }
            // Cache and TLB maintenance (MCR p15, c7 and c8, the ones that do not wait for an
            // interrupt) does nothing but count as a write to the coprocessor.
            let (crn, crm, opc2) = (opcode >> 16 & 15, opcode & 15, opcode >> 5 & 7);
            let maintenance = opcode & 0x0f10_0f10 == 0x0e00_0f10
                && opcode & 0x00e0_0000 == 0
                && (crn == 8 || crn == 7 && !matches!((crm, opc2), (0, 4) | (8, 2)));
            if ends && !self.thumb && self.arm9 && d.cond == AL && maintenance {
                self.cycles += 1;
                self.e.ldr(R0, CPU, offset_of!(Cpu, cp15_writes) as i32);
                self.e.alu_imm(Cond::Al, Op::Add, false, R0, R0, 1);
                self.e.str(R0, CPU, offset_of!(Cpu, cp15_writes) as i32);
                return Some(false);
            }
            return self.interpret(opcode, address, ends);
        }
        if let Insn::Transfer(t) = &d.insn {
            return self.transfer(t, d);
        }
        self.cycles += 1;
        match &d.insn {
            Insn::Dp(word) => self.data_processing(*word, cond_from(d.cond)?, d.pc_read),
            Insn::Mem(m) => self.memory(*m, cond_from(d.cond)?, d.pc_read),
            Insn::Branch { target, link } => {
                let cond = cond_from(d.cond)?;
                let guard = (cond != Cond::Al).then(|| self.e.b(invert(cond)));
                // A Thumb BL is two instructions to the interpreter, each a cycle.
                if d.size == 4 && self.thumb {
                    self.cycles += 1;
                }
                if let Some(lr) = link {
                    self.e.mov_imm(R2, *lr);
                    self.e.str(R2, CPU, reg_offset(14));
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
            Insn::BranchReg { rm, link } => self.branch_register(*rm, *link, cond_from(d.cond)?, d.pc_read),
            Insn::BranchExchange { target, link } => {
                // A Thumb BLX is two instructions to the interpreter, each a cycle.
                if d.size == 4 && self.thumb {
                    self.cycles += 1;
                }
                self.e.mov_imm(R2, *target);
                self.exchange(Some(*link), None)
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
        e, arm9, thumb, helpers, cycles: 0, dynamic: 0, dirty: false, longest: 0, cold: Vec::new(), stores: false,
        start: address, loops_chain, held_back: false, result: None,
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
        // The chain's tally of blocks that may have written (r1 is the Hardware, see the prologue).
        g.e.code[6] = 0xe3a0_2001; // mov r2, #1
        g.e.code[7] = 0xe580_0000 | R1 << 16 | R2 << 12 | offset_of!(Chain, stored) as u32; // str r2, [r1, #stored]
    } else {
        // The entire body shifts together, including all branch targets.
        g.e.code.drain(6..8);
    }
    let held_back = g.held_back;
    (Translation { stores: g.stores, words: g.e.code, bytes: at, instructions: count, max_cycles: longest }, held_back)
}

/// The code every block exit that knows where the guest goes next jumps to, for one core's block
/// table at `entries` and the code memory at `code`. In r0 the key (the address with the Thumb
/// state in bit 0), in r11 the cycles the chain has spent, in r4 and r5 the CPU and the bus (a
/// block's, still). When the time is not up and the table has a block for the key that Rust has
/// looked at since the last write to a watched page, it jumps to that block's second entry (past
/// the prologue); otherwise it hands the key back to the scheduler as the PC, with the cycles.
pub fn chain_stub(entries: usize, code: usize, _arm9: bool) -> Vec<u32> {
    let mut e = Emitter { code: Vec::new() };
    let chain = |field: usize| field as i32;
    e.ldr(R1, BUS, 0); // the Hardware, which starts with the chain's cells
    e.ldr(R2, R1, chain(offset_of!(Chain, deadline)));
    e.alu(Op::Cmp, 0, EXTRA, R2);
    let out_of_time = e.b(Cond::Hs);
    // The slot: the same hash as `Jit::run`'s, of the address.
    e.ubfx(R2, R0, 1, 16);
    e.alu_shifted(Cond::Al, Op::Eor, false, R2, R2, R0, Shift::Lsr(17));
    e.mov_imm(R3, entries as u32);
    e.alu_shifted(Cond::Al, Op::Add, false, R3, R3, R2, Shift::Lsl(5));
    e.ldr(R2, R3, offset_of!(Entry, key) as i32);
    e.alu(Op::Cmp, 0, R2, R0);
    let unknown = e.b(Cond::Ne);
    e.ldr(R2, R3, offset_of!(Entry, chain) as i32);
    e.ldr(CALL, R1, chain(offset_of!(Chain, stamp)));
    e.alu(Op::Cmp, 0, R2, CALL);
    let stale = e.b(Cond::Ne);
    e.ldr(R2, R3, offset_of!(Entry, code) as i32);
    e.alu_imm(Cond::Al, Op::Cmp, true, 0, R2, 0);
    let none = e.b(Cond::Eq);
    // The slot stores a one-based word offset. Keep r1 for the second entry.
    e.mov_imm(CALL, (code + 4 * (CHAIN_ENTRY - 1)) as u32);
    e.alu_shifted(Cond::Al, Op::Add, false, CALL, CALL, R2, Shift::Lsl(2));
    e.bx(CALL);
    for branch in [out_of_time, unknown, stale, none] {
        e.patch_here(branch);
    }
    e.alu_imm(Cond::Al, Op::Bic, false, R1, R0, 1);
    e.str(R1, CPU, reg_offset(15));
    e.mov(R0, EXTRA);
    e.pop(0x9ff0); // r4-r12, pc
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
            write_pages: 0,
            chain_loops: false,
            stub: 0,
        }
    }

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }
    fn halves(hs: &[u16]) -> Vec<u8> {
        hs.iter().flat_map(|h| h.to_le_bytes()).collect()
    }

    #[test]
    fn a_data_processing_instruction_keeps_its_operation_and_flags_in_scratch_registers() {
        // adds r0, r1, r2; then b +0 ends the block.
        let source = bytes(&[0xe091_0002, 0xea00_0000]);
        let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert_eq!(t.instructions, 2);
        assert_eq!(t.bytes, 8);
        // The block's prologue and its epilogue.
        assert_eq!(t.words[0], 0xe92d_5ff0, "push {{r4-r12, lr}}");
        assert_eq!(t.words.last(), Some(&0xe8bd_9ff0), "pop {{r4-r12, pc}}");
        // adds r9, r6, r7 with the guest's flags going back to the CPU state afterwards.
        assert!(t.words.contains(&0xe096_9007), "{:08x?}", t.words);
        assert!(t.words.contains(&0xe10f_0000), "mrs r0, cpsr writes the flags back");
        // add (1) + b (1 + 2 for the jump), all unconditional: 4 cycles.
        assert_eq!(t.max_cycles, 4);
    }

    #[test]
    fn only_a_guaranteed_result_supplies_the_next_alu_operands() {
        // The second instruction is add r1, r0, r0, lsl r0.
        for read_pages in [0, 0x3000] {
            let h = Helpers { read_pages, ..helpers() };
            for (first, add) in [
                (0xe3a0_0004, 0xe089_9919), // mov r0, #4 -> r9
                (0xe591_0000, 0xe080_9010), // ldr r0, [r1] -> r0
                (0x03a0_0004, 0xe086_9817), // moveq
                (0x03b0_0004, 0xe086_9817), // movseq under a guard
                (0x0591_0000, 0xe086_9817), // ldreq
            ] {
                let source = bytes(&[first, 0xe080_1010, 0xea00_0000]);
                let t = translate(&source, 0x0200_0000, false, true, &h, 8, Vec::new());
                assert!(t.words.contains(&add), "{first:08x}: {:08x?}", t.words);
            }
        }
    }

    #[test]
    fn a_replaced_result_is_stored_once_and_reused_for_a_memory_write() {
        // mov r0, #4; add r0, r0, #1; str r0, [r1]
        for (add, expected) in [(0xe280_0001, 1), (0x0280_0001, 2)] {
            let source = bytes(&[0xe3a0_0004, add, 0xe581_0000]);
            let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
            let store = 0x0584_9000 | reg_offset(0) as u32;
            assert_eq!(t.words.iter().filter(|w| **w & 0x0fff_ffff == store).count(), expected);
            assert_eq!(t.words.contains(&(0xe594_9000 | reg_offset(0) as u32)), expected == 2);
        }
    }

    #[test]
    fn range_and_alignment_are_checked_before_the_page_lookup() {
        // ldrb, ldrh and ldr into r0, all at [r1] without an offset.
        let h = Helpers { read_pages: 0x3000, ..helpers() };
        for (first, size) in [(0xe5d1_0000, 1), (0xe1d1_00b0, 2), (0xe591_0000, 4)] {
            let source = bytes(&[first, 0xea00_0000]);
            let t = translate(&source, 0x0200_0000, false, true, &h, 8, Vec::new());
            let test = t.words.iter().position(|w| w & 0xffff_f000 == 0xe316_0000).unwrap();
            let word = t.words[test];
            assert_eq!((word & 255).rotate_right(2 * (word >> 8 & 15)), 0xfc00_0000 | (size - 1));
            assert_eq!(t.words[test + 1] >> 24, 0x1a, "bne to the helper");
            assert_eq!(t.words[test + 2], 0xe1a0_c626, "lsr r12, r6, #12");
        }
    }

    #[test]
    fn conditions_stay_on_the_host_instruction_and_its_store() {
        // addeq r0, r1, r2
        let source = bytes(&[0x0081_0002, 0xea00_0000]);
        let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert!(t.words.contains(&0x0086_9007), "addeq r9, r6, r7: {:08x?}", t.words);
        let r0 = reg_offset(0) as u32;
        assert!(t.words.contains(&(0x0584_9000 | r0)), "streq r9, [r4, #r0]: {:08x?}", t.words);
    }

    #[test]
    fn a_conditional_instruction_that_sets_the_flags_tests_its_condition_once_in_front() {
        // addseq r0, r1, r2: its own flags would change what its store tests (found by jit_fuzz).
        let source = bytes(&[0x0091_0002, 0xea00_0000]);
        let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        let r0 = reg_offset(0) as u32;
        assert!(t.words.contains(&0xe096_9007), "adds r9, r6, r7 under the guard: {:08x?}", t.words);
        assert!(t.words.contains(&(0xe584_9000 | r0)), "str r9, [r4, #r0] under the guard: {:08x?}", t.words);
        assert!(!t.words.contains(&(0x0584_9000 | r0)), "no conditional store: {:08x?}", t.words);
        assert!(t.words.iter().any(|w| w >> 24 == 0x1a), "bne over the instruction: {:08x?}", t.words);
    }

    #[test]
    fn an_exit_that_knows_its_target_goes_through_the_chain_code() {
        // b +0, with the chain code at 0x5000: r0 gets the key, the cycles go into r11, and the
        // jump is a bx through r12 (where the block would have returned to its caller).
        let source = bytes(&[0xea00_0000]);
        let chained = Helpers { stub: 0x5000, ..helpers() };
        let t = translate(&source, 0x0200_0000, false, true, &chained, 8, Vec::new());
        assert!(t.words.contains(&0xe12f_ff1c), "bx r12: {:08x?}", t.words);
        // The branch costs its cycle and two more.
        assert!(t.words.contains(&0xe28b_b003), "add r11, r11, #3: {:08x?}", t.words);
        let unchained = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert!(!unchained.words.contains(&0xe12f_ff1c));
        assert!(t.words.len() < unchained.words.len() + 8);
        // A jump back a little is left to the scheduler (it looks for loops there), unless the
        // loop writes memory, which is never idle.
        let looping = bytes(&[0xeaff_fffe]);
        let t = translate(&looping, 0x0200_0000, false, true, &chained, 8, Vec::new());
        assert!(!t.words.contains(&0xe12f_ff1c), "a loop returns to the scheduler: {:08x?}", t.words);
        let writing = bytes(&[0xe581_0000, 0xeaff_fffd]); // str r0, [r1]; b -3 words (to the str)
        let t = translate(&writing, 0x0200_0000, false, true, &chained, 8, Vec::new());
        assert!(t.words.contains(&0xe12f_ff1c), "a loop that stores chains: {:08x?}", t.words);
    }

    #[test]
    fn the_games_memory_copy_loop_chains_to_itself() {
        // cmp r0, r12; ldmialt r0!, {r2}; strlt r2, [r1]; blt back: the tail of a copy the game runs
        // a thousand times a frame; a block with a store chains its jump back.
        let source = bytes(&[0xe150_000c, 0xb8b0_0004, 0xb581_2000, 0xbaff_fffb]);
        let tables = Helpers { read_pages: 0x3000, write_pages: 0x4000, stub: 0x5000, ..helpers() };
        let t = translate(&source, 0x0207_8688, false, true, &tables, 24, Vec::new());
        assert!(t.stores);
        let bx = t.words.iter().filter(|w| **w == 0xe12f_ff1c).count();
        assert!(bx >= 1, "the exits jump through the chain code: {:08x?}", t.words);
    }

    #[test]
    fn thumb_immediates_become_the_flag_setting_arm_forms() {
        // movs r0, #5; cmp r0, #3; bne +0 (a side exit); b -2.
        let source = halves(&[0x2005, 0x2803, 0xd100, 0xe7fe]);
        let t = translate(&source, 0x0200_0000, true, false, &helpers(), 8, Vec::new());
        assert_eq!(t.instructions, 4);
        assert!(t.words.contains(&0xe3b0_9005), "movs r9, #5");
        assert!(t.words.contains(&0xe359_0003), "cmp r9, #3 uses the result of movs");
        // The conditional branch leaves under an inverted guard (beq over the exit).
        assert!(t.words.iter().any(|w| w >> 24 == 0x0a), "a guard branch on EQ");
    }

    #[test]
    fn loads_and_stores_call_the_bus_helpers_under_their_condition() {
        // ldr r0, [r1, #4]; str r0, [r2]; b +0
        let source = bytes(&[0xe591_0004, 0xe582_0000, 0xea00_0000]);
        let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert_eq!(t.instructions, 3);
        let calls = t.words.iter().filter(|&&w| w == 0xe12f_ff3c).count();
        assert_eq!(calls, 2, "blx r12 for the load and for the store");
        // ldr: 1 + access + internal = 3, str: 1 + access = 2, b: 3.
        assert_eq!(t.max_cycles, 8);
    }

    #[test]
    fn what_cannot_trap_goes_to_the_interpreter_and_the_rest_ends_the_block() {
        // ldm r0, {r1, r2} (interpreted), then swi 0 which the block leaves alone.
        let source = bytes(&[0xe890_0006, 0xef00_0000]);
        let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert_eq!(t.instructions, 1);
        assert_eq!(t.bytes, 4, "the swi is not in the block");
        assert!(t.words.contains(&0xe12f_ff3c), "the helper call");
        // A block that starts on an instruction it leaves alone is empty.
        let t = translate(&bytes(&[0xef00_0000]), 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert!(t.words.is_empty() && t.bytes == 0 && t.instructions == 0);
        // ARM9-only instructions are not translated for the ARM7.
        let clz = bytes(&[0xe16f_0f11]);
        assert!(translate(&clz, 0x0200_0000, false, false, &helpers(), 8, Vec::new()).words.is_empty());
        assert!(!translate(&clz, 0x0200_0000, false, true, &helpers(), 8, Vec::new()).words.is_empty());
    }

    #[test]
    fn a_thumb_bl_pair_is_one_branch_with_both_halves_resolved() {
        // bl +0x100 from 0x02000000: hi 0xf000, lo 0xf880 (offset 0x100 >> 1 = 0x80).
        let source = halves(&[0xf000, 0xf880]);
        let t = translate(&source, 0x0200_0000, true, false, &helpers(), 8, Vec::new());
        assert_eq!(t.instructions, 2);
        assert_eq!(t.bytes, 4);
        // The target 0x02000104 (pc 0x02000004 + 0x100) and the link 0x02000005 are constants.
        assert!(t.words.windows(2).any(|w| w == [0xe300_1104, 0xe340_1200]), "movw/movt r1, 0x02000104");
    }

    #[test]
    fn blx_is_translated_on_the_arm9_only_and_ends_the_block() {
        // bl prefix + blx suffix, then a nop that must not be part of the block.
        let source = halves(&[0xf000, 0xe802, 0x46c0]);
        let t = translate(&source, 0x0200_0000, true, true, &helpers(), 8, Vec::new());
        assert_eq!((t.bytes, t.instructions, t.max_cycles), (4, 2, 4));
        assert!(translate(&source, 0x0200_0000, true, false, &helpers(), 8, Vec::new()).words.is_empty());
        // ARM: blx label, blx r3.
        let t = translate(&bytes(&[0xfa00_0001]), 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert_eq!((t.bytes, t.max_cycles), (4, 3));
        let t = translate(&bytes(&[0xe12f_ff33]), 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert_eq!((t.bytes, t.max_cycles), (4, 3));
        assert!(translate(&bytes(&[0xe12f_ff33]), 0x0200_0000, false, false, &helpers(), 8, Vec::new()).words.is_empty());
    }

    #[test]
    fn a_thumb_bl_costs_what_its_two_halves_cost_the_interpreter() {
        let t = translate(&halves(&[0xf000, 0xf802]), 0x0200_0000, true, true, &helpers(), 8, Vec::new());
        assert_eq!((t.bytes, t.max_cycles), (4, 4));
    }

    #[test]
    fn loads_of_r15_and_exception_returns_end_the_block_in_the_interpreter() {
        // ldr pc,[sp],#4 and subs pc,lr,#4, each after a mov that stays in the block.
        for op in [0xe49d_f004u32, 0xe25e_f004] {
            let t = translate(&bytes(&[0xe1a0_0000, op, 0xe1a0_0000]), 0x0200_0000, false, true, &helpers(), 8, Vec::new());
            assert_eq!((t.bytes, t.instructions), (8, 2), "{op:08x}");
        }
    }

    #[test]
    fn memory_accesses_go_through_the_page_tables_and_keep_a_helper_for_the_rest() {
        let tables = Helpers { read_pages: 0x3000, write_pages: 0x4000, ..helpers() };
        // ldr r0,[r1]; str r0,[r1,#4]; ldrne r0,[r1] (behind a branch that skips it); bx lr.
        let source = bytes(&[0xe591_0000, 0xe581_0004, 0x1591_0000, 0xe12f_ff1e]);
        for arm9 in [true, false] {
            let t = translate(&source, 0x0200_0000, false, arm9, &tables, 8, Vec::new());
            let page_shifts = t.words.iter().filter(|w| *w & 0xffff_ff00 == 0xe1a0_c600).count();
            assert_eq!(page_shifts, 3, "the loads and the store, the conditional one too");
            let blx = t.words.iter().filter(|w| *w & 0x0fff_ffff == 0x012f_ff3c).count();
            assert_eq!(blx, 3, "a cold call for each, after the block's last exit");
            let exit = t.words.iter().rposition(|w| *w == 0xe8bd_9ff0).unwrap();
            assert!(t.words[exit..].iter().filter(|w| *w & 0x0fff_ffff == 0x012f_ff3c).count() == 3);
        }
        // A build without tables calls helpers, the conditional access under its condition.
        let t = translate(&source, 0x0200_0000, false, true, &helpers(), 8, Vec::new());
        assert!(!t.words.iter().any(|w| *w & 0xffff_ff00 == 0xe1a0_c600));
    }

    #[test]
    fn block_transfers_are_native_on_the_arm9_with_the_interpreters_cycles() {
        let tables = Helpers { read_pages: 0x3000, write_pages: 0x4000, ..helpers() };
        // push {r4, lr}; pop {r4, pc}.
        let source = halves(&[0xb510, 0xbd10]);
        let t = translate(&source, 0x0200_0000, true, true, &tables, 8, Vec::new());
        assert_eq!((t.bytes, t.instructions), (4, 2));
        assert_eq!(t.max_cycles, 3 + 6, "1 + 2 stores, then 1 + 2 loads + 1 + a jump's 2");
        let exit = t.words.iter().position(|w| *w == 0xe8bd_9ff0).unwrap();
        assert!(!t.words[..exit].iter().any(|w| *w & 0x0fff_ffff == 0x012f_ff3c), "no call before the first exit");
        // Without tables, on the ARM7, with r15 stored or the base stored: the interpreter.
        let interprets = |t: &Translation| t.words.iter().any(|w| *w & 0x0fff_ffff == 0x012f_ff3c);
        assert!(interprets(&translate(&source, 0x0200_0000, true, true, &helpers(), 8, Vec::new())));
        assert!(interprets(&translate(&source, 0x0200_0000, true, false, &tables, 8, Vec::new())));
        for op in [0xe92d_8010u32, 0xe881_0003] {
            // stmdb sp!,{r4,pc}; stmia r1,{r0,r1}.
            let t = translate(&bytes(&[op]), 0x0200_0000, false, true, &tables, 8, Vec::new());
            assert!(!t.words[..t.words.iter().position(|w| *w == 0xe8bd_9ff0).unwrap()].iter().any(|w| *w & 0xffff_ff00 == 0xe1a0_c800), "{op:08x}");
        }
        // ldmia sp!,{r0}^ and a conditional ldmneia stay with the interpreter too.
        assert!(interprets(&translate(&bytes(&[0xe8fd_0001]), 0x0200_0000, false, true, &tables, 8, Vec::new())));
        assert!(interprets(&translate(&bytes(&[0x18bd_0001]), 0x0200_0000, false, true, &tables, 8, Vec::new())));
    }
}
