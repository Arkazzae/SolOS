//! Block compiler for the Allegrex: MIPS32r2 exactly as `cpu.rs` decodes it,
//! in 32-bit ARM. One block runs from its first address to a branch and its
//! delay slot together, or until an instruction the compiler leaves to the
//! interpreter, `MAX_INSNS` instructions, a `special` word or a page change —
//! the same places `plain_run` would stop between instructions, so the count
//! and the exit state a block returns are what the interpreter would report.
//!
//! Registers: r0-r3 cache guest registers that are always also written back
//! (memory stays the source of truth, so an exit or a call needs no flush),
//! r4 = `Cpu`, r5 = RAM, r6 = `Memory`, r7 = page versions, r8 = scratch for
//! load results, r9 = `TARGET` (the `pc` an exit commits). Faults never build
//! a `CpuError`: the block exits with FLAG set and leaves `pc` at the
//! instruction that faulted, and `plain_run` runs it again in the interpreter,
//! which produces the exact error, side effects and outcome.

use super::arm::{Cond, Emitter, Op, Reg, Shift, R0, R1, R2, R3, R12};
use super::{divide, fpu_execute, load_slow, store_slow, FLAG};
use crate::cpu::{self, Cpu};
use crate::fpu::{Fpu, CONDITION};
use crate::memory;
use crate::Psp;
use std::mem::offset_of;

/// The most guest instructions in one block.
pub const MAX_INSNS: u32 = 64;
/// Words of prologue: push, four argument moves, zeroed r0, its store.
pub const PROLOGUE: usize = 7;

const RAM_BASE: u32 = memory::RAM_BASE;
const RAM_SIZE: u32 = memory::RAM_SIZE as u32;

// Machine registers the prologue fixes for the block's whole length.
const CPU: Reg = 4;
const RAM: Reg = 5;
const MEM: Reg = 6;
const PAGES: Reg = 7;
const SPARE: Reg = 8;
const TARGET: Reg = 9;

// Offsets into `Cpu` (its first argument is r4), through `offset_of!` so the
// layout can never drift from the interpreter's.
const fn reg(n: u32) -> i32 {
    (offset_of!(Cpu, r) + 4 * n as usize) as i32
}
const HI: i32 = offset_of!(Cpu, hi) as i32;
const LO: i32 = offset_of!(Cpu, lo) as i32;
const PC: i32 = offset_of!(Cpu, pc) as i32;
const NEXT_PC: i32 = offset_of!(Cpu, next_pc) as i32;
const DS: i32 = cpu::DELAY_SLOT_OFFSET as i32;
const FPU_R: i32 = (offset_of!(Cpu, fpu) + offset_of!(Fpu, r)) as i32;
const FCR31: i32 = (offset_of!(Cpu, fpu) + offset_of!(Fpu, fcr31)) as i32;
const GEN: i32 = memory::WRITE_GENERATION_OFFSET as i32;

/// One compiled block: its code words, the instructions it declares to run,
/// and whether any of its exits needs the interpreter afterwards (FLAG).
pub type Block = (Vec<u32>, u32, bool);

/// Compiles the block starting at `pc`, or None when `pc` is not ours: a
/// delay slot, a `special` word, or an instruction the interpreter runs.
pub fn block(psp: &Psp, pc: u32) -> Option<Block> {
    // A delay slot is only ever reached through its branch (which commits the
    // pair), and `special` addresses are the kernel's to handle first.
    if psp.cpu.in_delay_slot() || psp.special(pc) {
        return None;
    }
    let Ok(first) = psp.memory.read_u32(pc) else {
        return None;
    };
    if !Ins::new(first).compiled() {
        return None;
    }
    let page = pc >> 12;
    let mut c = Compiler::new(psp);
    let mut at = pc;
    let mut ended = false;
    loop {
        // The next word starts a new block when it is off the page, marked
        // `special`, or over the size limit.
        if c.count >= MAX_INSNS || at >> 12 != page || psp.special(at) {
            break;
        }
        let Ok(word) = psp.memory.read_u32(at) else {
            break;
        };
        let ins = Ins::new(word);
        if !ins.compiled() {
            break;
        }
        if ins.is_branch() {
            // The delay slot belongs to its branch; a slot on the next page
            // ends the block before the branch, which the interpreter then
            // runs alone. `branch` compiles the pair and ends the block.
            if at.wrapping_add(4) >> 12 != page {
                break;
            }
            c.branch(&ins, at);
            ended = true;
            break;
        }
        c.instruction(&ins, at, false);
        at = at.wrapping_add(4);
    }
    // A count of zero (a branch whose slot is off the page) would make the
    // dispatcher loop; the interpreter runs the branch instead.
    if c.count == 0 {
        return None;
    }
    if !ended {
        c.end(at);
    }
    Some(c.finish())
}

/// One decoded instruction: its fields in MIPS numbering, and what the
/// compiler does with it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Ins {
    pub(super) word: u32,
    pub(super) kind: Kind,
    pub(super) rs: u32,
    pub(super) rt: u32,
    pub(super) rd: u32,
    pub(super) sa: u32,
    pub(super) imm: u32,
    pub(super) simm: u32,
}

impl Ins {
    pub(super) fn new(word: u32) -> Self {
        Self {
            kind: decode(word),
            word,
            rs: (word >> 21) & 31,
            rt: (word >> 16) & 31,
            rd: (word >> 11) & 31,
            sa: (word >> 6) & 31,
            imm: word & 0xffff,
            simm: word as i16 as i32 as u32,
        }
    }

    pub(super) fn compiled(&self) -> bool {
        !matches!(self.kind, Kind::Unsupported)
    }

    pub(super) fn is_branch(&self) -> bool {
        matches!(self.kind, Kind::Branch { .. } | Kind::Jump { .. } | Kind::JumpReg { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    /// SLL/SRL(ROTR)/SRA by `sa`: rt <<, rd.
    ShiftImm { op: ShiftOp },
    /// SLLV/SRLV(ROTRV)/SRAV by rs&31: rt, rd.
    ShiftReg { op: ShiftOp },
    /// ADD..SLTU, MAX/MIN excluded: rd = rs op rt.
    AluReg { op: RegOp },
    /// ADDI..XORI: rt = rs op immediate.
    AluImm { op: ImmOp },
    /// LUI.
    Lui,
    /// MOVZ/MOVN.
    MovCond { set: bool },
    /// MFHI/MTHI/MFLO/MTLO.
    HiLo { set: bool, hi: bool },
    /// CLZ/CLO.
    Clz { clo: bool },
    /// MULT/MULTU/MADD/MADDU/MSUB/MSUBU.
    Mul { acc: Acc, signed: bool },
    /// DIV/DIVU (the interpreter's divide helper, edge cases included).
    Div { signed: bool },
    /// MAX/MIN (signed).
    MaxMin { max: bool },
    /// EXT: rt = (rs >> sa) & mask.
    Ext,
    /// INS: rt's field replaced by rs's.
    Ins,
    /// BSHFL: WSBH/SEB/SEH/RBIT by sa.
    Bshfl,
    /// SYNC and Allegrex's SPECIAL3 NOP: run, no code.
    Nop,
    /// A conditional branch (BEQ..BC1T), with its comparison kind.
    Branch { cond: Cond, b: BKind, likely: bool, link: bool },
    /// J/JAL.
    Jump { link: bool },
    /// JR/JALR.
    JumpReg { link: bool },
    /// LB/LH/LW/LBU/LHU (LWC1 when `fpu`).
    Load { width: u8, signed: bool, fpu: bool },
    /// SB/SH/SW (SWC1 when `fpu`).
    Store { width: u8, fpu: bool },
    /// MFC1/MTC1.
    FpuMove { store: bool },
    /// COP1 arithmetic, run through the interpreter's `Fpu`.
    FpuOp,
    /// SYSCALL/BREAK, VFPU, LWL..CACHE, CFC1: the block ends before these.
    Unsupported,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShiftOp {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RegOp {
    Add,
    Addu,
    Sub,
    Subu,
    And,
    Or,
    Xor,
    Nor,
    Slt,
    Sltu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ImmOp {
    Add,
    Addu,
    Slt,
    Sltu,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Acc {
    None,
    Add,
    Sub,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BKind {
    /// BEQ/BNE/BLEZ/BGTZ: rt, or nothing for the zero comparisons.
    Cmp,
    /// BLTZ/BGEZ(+AL/+L): rs against zero.
    Regimm,
    /// BC1F/BC1T: the FPU condition bit.
    Fpu,
}

/// Decodes exactly the arms `step_instruction` matches: everything it runs
/// or rejects is mirrored here, so the block ends where the interpreter
/// would decide differently.
fn decode(word: u32) -> Kind {
    let op = word >> 26;
    let rs = (word >> 21) & 31;
    let rt = (word >> 16) & 31;
    let rd = (word >> 11) & 31;
    let sa = (word >> 6) & 31;
    let f = word & 63;
    match op {
        0 => match f {
            0x00 => Kind::ShiftImm { op: ShiftOp::Lsl },
            // SRL with an odd rs is ROTR (the interpreter's rotate).
            0x02 => Kind::ShiftImm { op: if rs & 1 != 0 { ShiftOp::Ror } else { ShiftOp::Lsr } },
            0x03 => Kind::ShiftImm { op: ShiftOp::Asr },
            0x04 => Kind::ShiftReg { op: ShiftOp::Lsl },
            0x06 => Kind::ShiftReg { op: if sa & 1 != 0 { ShiftOp::Ror } else { ShiftOp::Lsr } },
            0x07 => Kind::ShiftReg { op: ShiftOp::Asr },
            0x08 => Kind::JumpReg { link: false },
            0x09 => Kind::JumpReg { link: true },
            0x0a => Kind::MovCond { set: false },
            0x0b => Kind::MovCond { set: true },
            0x10 => Kind::HiLo { set: false, hi: true },
            0x11 => Kind::HiLo { set: true, hi: true },
            0x12 => Kind::HiLo { set: false, hi: false },
            0x13 => Kind::HiLo { set: true, hi: false },
            0x0f => Kind::Nop, // SYNC
            0x16 => Kind::Clz { clo: false },
            0x17 => Kind::Clz { clo: true },
            0x18 => Kind::Mul { acc: Acc::None, signed: true },
            0x19 => Kind::Mul { acc: Acc::None, signed: false },
            0x1a => Kind::Div { signed: true },
            0x1b => Kind::Div { signed: false },
            0x1c => Kind::Mul { acc: Acc::Add, signed: true },
            0x1d => Kind::Mul { acc: Acc::Add, signed: false },
            0x2e => Kind::Mul { acc: Acc::Sub, signed: true },
            0x2f => Kind::Mul { acc: Acc::Sub, signed: false },
            0x20 => Kind::AluReg { op: RegOp::Add },
            0x21 => Kind::AluReg { op: RegOp::Addu },
            0x22 => Kind::AluReg { op: RegOp::Sub },
            0x23 => Kind::AluReg { op: RegOp::Subu },
            0x24 => Kind::AluReg { op: RegOp::And },
            0x25 => Kind::AluReg { op: RegOp::Or },
            0x26 => Kind::AluReg { op: RegOp::Xor },
            0x27 => Kind::AluReg { op: RegOp::Nor },
            0x2a => Kind::AluReg { op: RegOp::Slt },
            0x2b => Kind::AluReg { op: RegOp::Sltu },
            0x2c => Kind::MaxMin { max: true },
            0x2d => Kind::MaxMin { max: false },
            // 0x0c/0x0d SYSCALL/BREAK run through the interpreter.
            _ => Kind::Unsupported,
        },
        // REGIMM: rt 0..=3 and 16..=19 branch, 16..=19 link, rt bit 1 the
        // comparison and bit 2 whether the slot is annulled when not taken.
        1 if matches!(rt, 0..=3 | 16..=19) => Kind::Branch {
            cond: if rt & 1 == 0 { Cond::Lt } else { Cond::Ge },
            b: BKind::Regimm,
            likely: rt & 2 != 0,
            link: rt & 16 != 0,
        },
        2 => Kind::Jump { link: false },
        3 => Kind::Jump { link: true },
        4 | 5 | 6 | 7 | 20 | 21 | 22 | 23 => Kind::Branch {
            cond: match op & 3 {
                0 => Cond::Eq,
                1 => Cond::Ne,
                2 => Cond::Le,
                _ => Cond::Gt,
            },
            b: BKind::Cmp,
            likely: op >= 20,
            link: false,
        },
        8 => Kind::AluImm { op: ImmOp::Add },
        9 => Kind::AluImm { op: ImmOp::Addu },
        10 => Kind::AluImm { op: ImmOp::Slt },
        11 => Kind::AluImm { op: ImmOp::Sltu },
        12 => Kind::AluImm { op: ImmOp::And },
        13 => Kind::AluImm { op: ImmOp::Or },
        14 => Kind::AluImm { op: ImmOp::Xor },
        15 => Kind::Lui,
        17 => match rs {
            0 => Kind::FpuMove { store: false },
            4 => Kind::FpuMove { store: true },
            // BC1: rt bit 0 selects the sense of the condition, bit 1 the
            // annulment; CFC1/CTC1 and the rest end the block.
            8 if rt <= 3 => Kind::Branch {
                cond: if rt & 1 == 0 { Cond::Eq } else { Cond::Ne },
                b: BKind::Fpu,
                likely: rt & 2 != 0,
                link: false,
            },
            16 | 20 => Kind::FpuOp,
            _ => Kind::Unsupported,
        },
        31 => match f {
            0 if sa + rd < 32 => Kind::Ext,
            4 if rd >= sa => Kind::Ins,
            0x18 => Kind::Nop, // Allegrex encodes this SPECIAL3 space as NOP
            0x20 => Kind::Bshfl,
            _ => Kind::Unsupported,
        },
        32 => Kind::Load { width: 1, signed: true, fpu: false },
        33 => Kind::Load { width: 2, signed: true, fpu: false },
        35 => Kind::Load { width: 4, signed: false, fpu: false },
        36 => Kind::Load { width: 1, signed: false, fpu: false },
        37 => Kind::Load { width: 2, signed: false, fpu: false },
        49 => Kind::Load { width: 4, signed: false, fpu: true },
        40 => Kind::Store { width: 1, fpu: false },
        41 => Kind::Store { width: 2, fpu: false },
        43 => Kind::Store { width: 4, fpu: false },
        57 => Kind::Store { width: 4, fpu: true },
        // VFPU, LWL/LWR/SWL/SWR, LL/SC, CACHE and the rest run interpreted.
        _ => Kind::Unsupported,
    }
}

/// Which `load_slow` kind reads like the interpreter's load.
pub(super) fn load_kind(width: u8, signed: bool) -> u32 {
    match (width, signed) {
        (1, true) => 0,
        (2, true) => 1,
        (1, false) => 3,
        (2, false) => 4,
        _ => 2,
    }
}

/// The out-of-line stubs of one block.
struct Cold {
    e: Emitter,
    /// (branch in the main code, its target here).
    into: Vec<(usize, usize)>,
    /// (branch here, its target in the main code).
    back: Vec<(usize, usize)>,
    /// Branches here to the shared exit epilogue.
    exits: Vec<usize>,
}

impl Cold {
    fn new() -> Self {
        Self { e: Emitter::default(), into: Vec::new(), back: Vec::new(), exits: Vec::new() }
    }
}

struct Compiler<'a> {
    e: Emitter,
    /// Guest register n held by ARM register `slot`, while `e.written`'s bit
    /// is clear (any emitted write invalidates the claim).
    known: [Option<u32>; 4],
    exits: Vec<usize>,
    cold: Cold,
    in_cold: bool,
    count: u32,
    flagged: bool,
    psp: &'a Psp,
}

impl<'a> Compiler<'a> {
    fn new(psp: &'a Psp) -> Self {
        let mut e = Emitter { code: Vec::with_capacity(256), written: 0 };
        e.push(0x4ff8); // {r3-r11, lr}: 40 bytes, keeps SP 8-byte aligned
        e.mov(CPU, R0);
        e.mov(RAM, R1);
        e.mov(MEM, R2);
        e.mov(PAGES, R3);
        // The interpreter zeroes r0 before every step; memory's copy of it
        // must read as zero too, whatever a forced step left there.
        e.mov_imm(R0, 0);
        e.str(R0, CPU, reg(0));
        debug_assert_eq!(e.here(), PROLOGUE, "the prologue is the shape mod.rs documents");
        Self {
            e,
            known: [None; 4],
            exits: Vec::new(),
            cold: Cold::new(),
            in_cold: false,
            count: 0,
            flagged: false,
            psp,
        }
    }

    // --- the register cache ---------------------------------------------

    /// Which ARM register holds guest register `n` right now.
    fn remembered(&self, n: u32) -> Option<Reg> {
        (0..4)
            .find(|&slot| self.known[slot] == Some(n) && self.e.written & (1 << slot) == 0)
            .map(|slot| slot as Reg)
    }

    /// The register to read `n` from: `arm` if it already holds it.
    fn holding(&self, n: u32, arm: Reg) -> Option<Reg> {
        if arm < 4 && self.known[arm as usize] == Some(n) && self.e.written & (1 << arm) == 0 {
            Some(arm)
        } else {
            self.remembered(n)
        }
    }

    fn know(&mut self, arm: Reg, n: u32) {
        if arm < 4 {
            self.known[arm as usize] = Some(n);
            self.e.written &= !(1 << arm);
        }
    }

    fn forget(&mut self, n: u32) {
        for slot in &mut self.known {
            if *slot == Some(n) {
                *slot = None;
            }
        }
    }

    /// Reads guest register `n` into `arm` (r0 always reads as zero).
    fn load_reg(&mut self, arm: Reg, n: u32) {
        match self.holding(n, arm) {
            Some(held) if held == arm => {}
            Some(held) => self.e.mov(arm, held),
            None if n == 0 => self.e.mov_imm(arm, 0),
            None => self.e.ldr(arm, CPU, reg(n)),
        }
        self.know(arm, n);
    }

    /// Writes `arm` back as guest register `n`, so memory stays current.
    fn store_reg(&mut self, arm: Reg, n: u32) {
        if n != 0 {
            self.e.str(arm, CPU, reg(n));
            self.forget(n);
            self.know(arm, n);
        }
    }

    // --- structure: calls, cold paths, exits ----------------------------

    fn call(&mut self, function: usize) {
        self.e.mov_imm(R12, function as u32);
        self.e.blx(R12);
    }

    /// Emits `body` out of line (into the cold stubs) for the branches in
    /// `from`, then lets the main code continue.
    fn out_of_line(&mut self, from: &[usize], body: impl FnOnce(&mut Self)) {
        std::mem::swap(&mut self.e, &mut self.cold.e);
        let start = self.e.here();
        self.in_cold = true;
        body(self);
        self.in_cold = false;
        std::mem::swap(&mut self.e, &mut self.cold.e);
        for &branch in from {
            self.cold.into.push((branch, start));
        }
        // Whatever the stub did to r0-r3/r12, the main code's claims are
        // only safe if it reloads them: memory has the current values.
        self.e.written |= 0x500f;
    }

    /// A jump back into the main code from a stub.
    fn back_to(&mut self, target: usize) {
        let branch = self.e.b(Cond::Al);
        self.cold.back.push((branch, target));
    }

    /// The count in r0 and a jump to the exit epilogue.
    fn exit(&mut self, count: u32) {
        self.e.mov_imm(R0, count);
        let branch = self.e.b(Cond::Al);
        if self.in_cold {
            self.cold.exits.push(branch);
        } else {
            self.exits.push(branch);
        }
    }

    /// An exit that commits the delay slot's state itself: `pc` at the slot,
    /// `next_pc` at the branch's target, flag set, and out.
    fn slot_exit(&mut self, slot_pc: u32, count: u32, flag: bool) {
        if flag {
            self.flagged = true;
        }
        self.e.mov_imm(R1, slot_pc);
        self.e.str(R1, CPU, PC);
        self.e.str(TARGET, CPU, NEXT_PC);
        self.e.mov_imm(R1, 1);
        self.e.strb(R1, CPU, DS);
        self.e.mov_imm(R0, count | if flag { FLAG } else { 0 });
        self.e.pop(0x8ff8);
    }

    /// The interpreter runs the faulting instruction: leave `pc` there (in
    /// the slot's state when `delay`) with FLAG, count not including it.
    fn fault_inline(&mut self, pc: u32, delay: bool) {
        if delay {
            self.slot_exit(pc, self.count, true);
        } else {
            self.flagged = true;
            self.e.mov_imm(TARGET, pc);
            self.exit(self.count | FLAG);
        }
    }

    /// A conditional fault at `from` (overflow, a bad access).
    fn fault(&mut self, from: usize, pc: u32, delay: bool) {
        self.out_of_line(&[from], |c| c.fault_inline(pc, delay));
    }

    /// ADD/SUB trap: `adds`/`subs` already set V.
    fn overflow(&mut self, pc: u32, delay: bool) {
        let from = self.e.b(Cond::Vs);
        self.fault(from, pc, delay);
    }

    // --- instructions ---------------------------------------------------

    fn instruction(&mut self, ins: &Ins, pc: u32, delay: bool) {
        match ins.kind {
            Kind::ShiftImm { op } => {
                self.load_reg(R0, ins.rt);
                // Amount 0 leaves the value alone; LSR/ROR #0 would not
                // (they mean #32/RRX), so no shift is emitted.
                if ins.sa != 0 {
                    let shift = match op {
                        ShiftOp::Lsl => Shift::Lsl(ins.sa),
                        ShiftOp::Lsr => Shift::Lsr(ins.sa),
                        ShiftOp::Asr => Shift::Asr(ins.sa),
                        ShiftOp::Ror => Shift::Ror(ins.sa),
                    };
                    self.e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, R0, shift);
                }
                self.store_reg(R0, ins.rd);
            }
            Kind::ShiftReg { op } => {
                self.load_reg(R0, ins.rt);
                self.load_reg(R1, ins.rs);
                // The low 5 bits: masked, register LSR/ROR behave like Rust's
                // shift and rotate (both modulo 32) with no #32 special case.
                self.e.alu_imm(Cond::Al, Op::And, false, R1, R1, 31);
                let shift = match op {
                    ShiftOp::Lsl => Shift::LslReg(R1),
                    ShiftOp::Lsr => Shift::LsrReg(R1),
                    ShiftOp::Asr => Shift::AsrReg(R1),
                    ShiftOp::Ror => Shift::RorReg(R1),
                };
                self.e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, R0, shift);
                self.store_reg(R0, ins.rd);
            }
            Kind::AluReg { op } => self.alu_reg(op, ins, pc, delay),
            Kind::AluImm { op } => self.alu_imm(op, ins, pc, delay),
            Kind::Lui => {
                self.e.mov_imm(R0, ins.imm << 16);
                self.store_reg(R0, ins.rt);
            }
            Kind::MovCond { set } => {
                if ins.rd != 0 {
                    // The condition is checked first, so `rd` may keep its
                    // value: it is forgotten and re-read, never assumed.
                    self.load_reg(R0, ins.rs);
                    self.load_reg(R1, ins.rt);
                    self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R1, 0);
                    self.e.str_cond(if set { Cond::Ne } else { Cond::Eq }, R0, CPU, reg(ins.rd));
                    self.forget(ins.rd);
                }
            }
            Kind::HiLo { set, hi } => {
                let field = if hi { HI } else { LO };
                if set {
                    self.load_reg(R0, ins.rs);
                    self.e.str(R0, CPU, field);
                } else {
                    self.e.ldr(R0, CPU, field);
                    self.store_reg(R0, ins.rd);
                }
            }
            Kind::Clz { clo } => {
                self.load_reg(R0, ins.rs);
                if clo {
                    // CLO = CLZ(~x).
                    self.e.alu(Op::Mvn, R0, 0, R0);
                }
                self.e.clz(R0, R0);
                self.store_reg(R0, ins.rd);
            }
            Kind::Mul { acc, signed } => {
                self.load_reg(R2, ins.rs);
                self.load_reg(R3, ins.rt);
                self.e.mull(signed, R0, R1, R2, R3);
                if acc != Acc::None {
                    self.e.ldr(R2, CPU, LO);
                    self.e.ldr(R3, CPU, HI);
                    match acc {
                        // product + HI:LO, and previous - product for MSUB.
                        Acc::Add => {
                            self.e.alu_shifted(Cond::Al, Op::Add, true, R0, R0, R2, Shift::Lsl(0));
                            self.e.alu_shifted(Cond::Al, Op::Adc, false, R1, R1, R3, Shift::Lsl(0));
                        }
                        Acc::Sub => {
                            self.e.alu_shifted(Cond::Al, Op::Sub, true, R0, R2, R0, Shift::Lsl(0));
                            self.e.alu_shifted(Cond::Al, Op::Sbc, false, R1, R3, R1, Shift::Lsl(0));
                        }
                        Acc::None => unreachable!("guarded above"),
                    }
                }
                self.e.str(R0, CPU, LO);
                self.e.str(R1, CPU, HI);
            }
            Kind::Div { signed } => {
                // The helper reproduces the interpreter's HI/LO edge cases
                // (division by zero, MIN / -1) exactly.
                self.load_reg(R1, ins.rs);
                self.load_reg(R2, ins.rt);
                self.e.mov(R0, CPU);
                self.e.mov_imm(R3, u32::from(signed));
                self.call(divide as usize);
            }
            Kind::MaxMin { max } => {
                self.load_reg(R0, ins.rs);
                self.load_reg(R1, ins.rt);
                self.e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
                if max {
                    self.e.alu_shifted(Cond::Lt, Op::Mov, false, R2, 0, R1, Shift::Lsl(0));
                    self.e.alu_shifted(Cond::Ge, Op::Mov, false, R2, 0, R0, Shift::Lsl(0));
                } else {
                    self.e.alu_shifted(Cond::Gt, Op::Mov, false, R2, 0, R1, Shift::Lsl(0));
                    self.e.alu_shifted(Cond::Le, Op::Mov, false, R2, 0, R0, Shift::Lsl(0));
                }
                self.store_reg(R2, ins.rd);
            }
            Kind::Ext => {
                // rt = (rs >> sa) & low (rd + 1) bits.
                self.load_reg(R0, ins.rs);
                if ins.sa != 0 {
                    self.e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, R0, Shift::Lsr(ins.sa));
                }
                if ins.rd != 31 {
                    self.e.mov_imm(R1, u32::MAX >> (31 - ins.rd));
                    self.e.alu(Op::And, R0, R0, R1);
                }
                self.store_reg(R0, ins.rt);
            }
            Kind::Ins => {
                // rt = (rt & !mask) | ((rs << sa) & mask), mask = sa..=rd.
                self.load_reg(R0, ins.rs);
                self.load_reg(R1, ins.rt);
                let mask = (u32::MAX >> (31 - (ins.rd - ins.sa))) << ins.sa;
                self.e.alu_shifted(Cond::Al, Op::Mov, false, R2, 0, R0, Shift::Lsl(ins.sa));
                self.e.mov_imm(R3, mask);
                self.e.alu(Op::And, R2, R2, R3);
                self.e.alu(Op::Bic, R1, R1, R3);
                self.e.alu(Op::Orr, R1, R1, R2);
                self.store_reg(R1, ins.rt);
            }
            Kind::Bshfl => {
                self.load_reg(R0, ins.rt);
                match ins.sa {
                    // The interpreter's ByteSwap, by sa: WSBH, then SEB/SEH,
                    // with RBIT as the catch-all it uses.
                    0..=15 if ins.sa & 1 == 0 => self.e.rev16(R1, R0),
                    0..=15 => self.e.rev(R1, R0),
                    16..=19 => self.e.sxtb(R1, R0),
                    24..=27 => self.e.sxth(R1, R0),
                    _ => self.e.rbit(R1, R0),
                }
                self.store_reg(R1, ins.rd);
            }
            Kind::Nop => {}
            Kind::Load { width, signed, fpu } => {
                self.load(ins, width, signed, fpu, pc, delay);
            }
            Kind::Store { width, fpu } => {
                self.store(ins, width, fpu, pc, delay);
            }
            Kind::FpuMove { store } => {
                if store {
                    self.load_reg(R0, ins.rt);
                    self.e.str(R0, CPU, FPU_R + 4 * ins.rd as i32);
                } else {
                    self.e.ldr(R0, CPU, FPU_R + 4 * ins.rd as i32);
                    self.store_reg(R0, ins.rt);
                }
            }
            Kind::FpuOp => {
                // The interpreter's own Fpu computes flags and results; a
                // nonzero return ends the block for a re-run that raises the
                // exact FloatingPoint error.
                self.e.mov(R0, CPU);
                self.e.mov_imm(R1, ins.word);
                self.call(fpu_execute as usize);
                self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R0, 0);
                let from = self.e.b(Cond::Ne);
                self.fault(from, pc, delay);
            }
            Kind::Branch { .. } | Kind::Jump { .. } | Kind::JumpReg { .. } | Kind::Unsupported => {
                unreachable!("branches go through branch(), unsupported never compiles")
            }
        }
        self.count += 1;
    }

    fn alu_reg(&mut self, op: RegOp, ins: &Ins, pc: u32, delay: bool) {
        use RegOp::*;
        self.load_reg(R0, ins.rs);
        self.load_reg(R1, ins.rt);
        match op {
            Add => {
                self.e.alu_shifted(Cond::Al, Op::Add, true, R0, R0, R1, Shift::Lsl(0));
                self.overflow(pc, delay);
            }
            Sub => {
                self.e.alu_shifted(Cond::Al, Op::Sub, true, R0, R0, R1, Shift::Lsl(0));
                self.overflow(pc, delay);
            }
            Addu => self.e.alu(Op::Add, R0, R0, R1),
            Subu => self.e.alu(Op::Sub, R0, R0, R1),
            And => self.e.alu(Op::And, R0, R0, R1),
            Or => self.e.alu(Op::Orr, R0, R0, R1),
            Xor => self.e.alu(Op::Eor, R0, R0, R1),
            Nor => {
                self.e.alu(Op::Orr, R0, R0, R1);
                self.e.alu(Op::Mvn, R0, 0, R0);
            }
            Slt => {
                self.e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
                self.e.alu_imm(Cond::Lt, Op::Mov, false, R0, 0, 1);
                self.e.alu_imm(Cond::Ge, Op::Mov, false, R0, 0, 0);
            }
            Sltu => {
                self.e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
                self.e.alu_imm(Cond::Lo, Op::Mov, false, R0, 0, 1);
                self.e.alu_imm(Cond::Hs, Op::Mov, false, R0, 0, 0);
            }
        }
        // The trap paths branch away before rd is committed.
        self.store_reg(R0, ins.rd);
    }

    fn alu_imm(&mut self, op: ImmOp, ins: &Ins, pc: u32, delay: bool) {
        use ImmOp::*;
        self.load_reg(R0, ins.rs);
        match op {
            Add => {
                // The sign-extended immediate may not encode; through r1.
                self.e.mov_imm(R1, ins.simm);
                self.e.alu_shifted(Cond::Al, Op::Add, true, R0, R0, R1, Shift::Lsl(0));
                self.overflow(pc, delay);
            }
            Addu => self.e.add_imm(R0, R0, ins.simm, R1),
            Slt => {
                // Compared against the sign-extended immediate, unsigned for
                // SLTIU (as the interpreter's `a < signed_immediate`).
                self.e.mov_imm(R1, ins.simm);
                self.e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
                self.e.alu_imm(Cond::Lt, Op::Mov, false, R0, 0, 1);
                self.e.alu_imm(Cond::Ge, Op::Mov, false, R0, 0, 0);
            }
            Sltu => {
                self.e.mov_imm(R1, ins.simm);
                self.e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
                self.e.alu_imm(Cond::Lo, Op::Mov, false, R0, 0, 1);
                self.e.alu_imm(Cond::Hs, Op::Mov, false, R0, 0, 0);
            }
            // ANDI/ORI/XORI take the immediate zero-extended.
            And | Or | Xor => {
                let (alu, imm) = match op {
                    And => (Op::And, ins.imm),
                    Or => (Op::Orr, ins.imm),
                    _ => (Op::Eor, ins.imm),
                };
                if !self.e.alu_imm(Cond::Al, alu, false, R0, R0, imm) {
                    self.e.mov_imm(R1, imm);
                    self.e.alu(alu, R0, R0, R1);
                }
            }
        }
        self.store_reg(R0, ins.rt);
    }

    // --- memory ---------------------------------------------------------

    /// r0 = the effective address (rs + sign-extended immediate).
    fn address(&mut self, ins: &Ins) {
        self.load_reg(R0, ins.rs);
        self.e.add_imm(R0, R0, ins.simm, R1);
    }

    fn load(&mut self, ins: &Ins, width: u8, signed: bool, fpu: bool, pc: u32, delay: bool) {
        self.address(ins);
        let mut from = Vec::new();
        if width > 1 {
            self.e.alu_imm(Cond::Al, Op::Tst, true, 0, R0, u32::from(width - 1));
            from.push(self.e.b(Cond::Ne));
        }
        self.e.alu_imm(Cond::Al, Op::Bic, false, R1, R0, 0xc000_0000);
        self.e.alu_imm(Cond::Al, Op::Sub, false, R1, R1, RAM_BASE);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R1, RAM_SIZE);
        from.push(self.e.b(Cond::Hi));
        self.e.alu_imm(Cond::Al, Op::Add, false, R3, R1, width as u32);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R3, RAM_SIZE);
        from.push(self.e.b(Cond::Hi));
        // The result lands in r8: it is never a cached guest register, so no
        // claim can go stale around it.
        match (width, signed) {
            (1, true) => self.e.ldrsb_reg(SPARE, RAM, R1),
            (1, false) => self.e.ldrb_reg(SPARE, RAM, R1),
            (2, true) => self.e.ldrsh_reg(SPARE, RAM, R1),
            (2, false) => self.e.ldrh_reg(SPARE, RAM, R1),
            _ => self.e.ldr_reg(SPARE, RAM, R1),
        }
        let done = self.e.here();
        if fpu {
            self.e.str(SPARE, CPU, FPU_R + 4 * ins.rt as i32);
        } else if ins.rt != 0 {
            self.e.str(SPARE, CPU, reg(ins.rt));
            self.forget(ins.rt);
        }
        let kind = load_kind(width, signed);
        self.out_of_line(&from, |c| {
            c.e.mov(R1, R0);
            c.e.mov(R0, MEM);
            c.e.mov_imm(R2, kind);
            c.call(load_slow as usize);
            c.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R0, 0);
            let failed = c.e.b(Cond::Ne);
            c.e.mov(SPARE, R1);
            c.back_to(done);
            c.e.patch_here(failed);
            c.fault_inline(pc, delay);
        });
    }

    fn store(&mut self, ins: &Ins, width: u8, fpu: bool, pc: u32, delay: bool) {
        self.address(ins);
        if fpu {
            self.e.ldr(R2, CPU, FPU_R + 4 * ins.rt as i32);
        } else {
            self.load_reg(R2, ins.rt);
        }
        let mut from = Vec::new();
        if width > 1 {
            self.e.alu_imm(Cond::Al, Op::Tst, true, 0, R0, u32::from(width - 1));
            from.push(self.e.b(Cond::Ne));
        }
        self.e.alu_imm(Cond::Al, Op::Bic, false, R1, R0, 0xc000_0000);
        self.e.alu_imm(Cond::Al, Op::Sub, false, R1, R1, RAM_BASE);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R1, RAM_SIZE);
        from.push(self.e.b(Cond::Hi));
        self.e.alu_imm(Cond::Al, Op::Add, false, R3, R1, width as u32);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R3, RAM_SIZE);
        from.push(self.e.b(Cond::Hi));
        match width {
            1 => self.e.strb_reg(R2, RAM, R1),
            2 => self.e.strh_reg(R2, RAM, R1),
            _ => self.e.str_reg(R2, RAM, R1),
        }
        // Every guest store advances the write generation, as `write_u*` do.
        self.e.ldr(R2, MEM, GEN);
        self.e.alu_imm(Cond::Al, Op::Add, true, R2, R2, 1);
        self.e.ldr(R3, MEM, GEN + 4);
        self.e.alu_imm(Cond::Al, Op::Adc, false, R3, R3, 0);
        self.e.str(R2, MEM, GEN);
        self.e.str(R3, MEM, GEN + 4);
        // Then the page version, exactly as `bump_pages` does: only pages
        // that hold code have one, and only they are checked.
        self.e.alu_imm(Cond::Al, Op::Bic, false, R2, R1, 0xc00);
        self.e.ldr_lsr(R3, PAGES, R2, 10);
        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R3, 0);
        let version = self.e.b(Cond::Ne);
        let done = self.e.here();
        let kind = if width == 1 { 0 } else if width == 2 { 1 } else { 2 };
        // The slow path only succeeds outside RAM (RAM in range is fast,
        // unaligned RAM fails in the helper), so it needs no version bump of
        // its own; a `Memory` write bumps the generation by itself.
        self.out_of_line(&from, |c| {
            c.e.mov(R1, R0);
            c.e.mov(R0, MEM);
            c.e.mov_imm(R3, kind);
            c.call(store_slow as usize);
            c.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R0, 0);
            let failed = c.e.b(Cond::Ne);
            c.back_to(done);
            c.e.patch_here(failed);
            c.fault_inline(pc, delay);
        });
        self.out_of_line(&[version], |c| {
            // A version at all means this word is code the write just
            // changed: bump it (as `bump_pages` does) and, outside a delay
            // slot, end the block so the next instruction is looked up fresh.
            c.e.alu_imm(Cond::Al, Op::Add, false, R3, R3, 1);
            c.e.str_lsr(R3, PAGES, R2, 10);
            if delay {
                c.back_to(done);
            } else {
                c.e.mov_imm(TARGET, pc.wrapping_add(4));
                c.exit(c.count + 1);
            }
        });
    }

    // --- branch pairs ---------------------------------------------------

    /// A branch: `count` gains the branch itself, then the delay slot runs
    /// inside the same block (or exits, when the compiler leaves it to the
    /// interpreter), and the pair ends the block.
    fn branch(&mut self, ins: &Ins, pc: u32) {
        self.count += 1;
        match ins.kind {
            Kind::Jump { link } => {
                let target = (pc.wrapping_add(4) & 0xf000_0000) | ((ins.word & 0x03ff_ffff) << 2);
                self.e.mov_imm(TARGET, target);
                if link {
                    self.link(31, pc);
                }
                if self.slot(pc) {
                    self.end_branch();
                }
            }
            Kind::JumpReg { link } => {
                // The target is read before the link, as the interpreter
                // reads `a` before writing `rd`.
                self.load_reg(TARGET, ins.rs);
                self.e.alu_imm(Cond::Al, Op::Bic, false, TARGET, TARGET, 3);
                if link {
                    self.link(ins.rd, pc);
                }
                if self.slot(pc) {
                    self.end_branch();
                }
            }
            Kind::Branch { cond, b, likely, link } => {
                match b {
                    BKind::Regimm => {
                        self.load_reg(R0, ins.rs);
                        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R0, 0);
                    }
                    BKind::Cmp if matches!(cond, Cond::Le | Cond::Gt) => {
                        self.load_reg(R0, ins.rs);
                        self.e.alu_imm(Cond::Al, Op::Cmp, true, 0, R0, 0);
                    }
                    BKind::Cmp => {
                        self.load_reg(R0, ins.rs);
                        self.load_reg(R1, ins.rt);
                        self.e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
                    }
                    BKind::Fpu => {
                        self.e.ldr(R0, CPU, FCR31);
                        self.e.alu_imm(Cond::Al, Op::Tst, true, 0, R0, CONDITION);
                    }
                }
                if link {
                    self.link(31, pc);
                }
                let taken = pc.wrapping_add(4).wrapping_add(ins.simm << 2);
                // TARGET is the not-taken continuation (pc + 8: past the
                // slot), overwritten with the target when the flags agree.
                self.e.mov_imm(TARGET, pc.wrapping_add(8));
                self.e.movw(cond, TARGET, taken);
                self.e.movt(cond, TARGET, taken >> 16);
                if likely {
                    // Not taken: the branch alone retires and the slot is
                    // annulled (pc = pc + 8). Taken: the slot runs.
                    let to_slot = self.e.b(cond);
                    self.exit(self.count);
                    self.e.patch_here(to_slot);
                    if self.slot(pc) {
                        self.end_branch();
                    }
                } else if self.slot(pc) {
                    self.end_branch();
                }
            }
            _ => unreachable!("branch() called for a non-branch"),
        }
    }

    /// `pc` into the guest's link register (r0 never, as `write_reg` skips it).
    fn link(&mut self, rd: u32, pc: u32) {
        if rd != 0 {
            self.e.mov_imm(R0, pc.wrapping_add(8));
            self.store_reg(R0, rd);
        }
    }

    /// The delay slot: compiled inline when the compiler models it, else an
    /// exit that leaves the interpreter to run exactly that one instruction.
    /// Returns whether it compiled (only then does the caller end the pair).
    fn slot(&mut self, pc: u32) -> bool {
        let slot_pc = pc.wrapping_add(4);
        // `special` stops `plain_run` at the slot on its own (no FLAG).
        if self.psp.special(slot_pc) {
            self.slot_exit(slot_pc, self.count, false);
            return false;
        }
        let Ok(word) = self.psp.memory.read_u32(slot_pc) else {
            self.slot_exit(slot_pc, self.count, true);
            return false;
        };
        let ins = Ins::new(word);
        // An unsupported slot and a branch in a delay slot both make the
        // interpreter take the step: FLAG, then `cpu.step` decides (the
        // latter raising BranchInDelaySlot).
        if !ins.compiled() || ins.is_branch() {
            self.slot_exit(slot_pc, self.count, true);
            return false;
        }
        self.instruction(&ins, slot_pc, true);
        true
    }

    /// `TARGET` is the completed pair's target; the block ends after it.
    fn end_branch(&mut self) {
        self.exit(self.count);
    }

    /// The next instruction is where a plain block stops: `TARGET` there and
    /// the count in r0, ready for the epilogue this falls into.
    fn end(&mut self, at: u32) {
        self.e.mov_imm(TARGET, at);
        self.e.mov_imm(R0, self.count);
    }

    /// The exit epilogue every `exit` jumps to: commit TARGET as `pc`, the
    /// word after it as `next_pc`, no delay slot, and return in r0.
    fn finish(mut self) -> Block {
        let epilogue = self.e.here();
        self.e.str(TARGET, CPU, PC);
        self.e.add_imm(R1, TARGET, 4, R2);
        self.e.str(R1, CPU, NEXT_PC);
        self.e.mov_imm(R1, 0);
        self.e.strb(R1, CPU, DS);
        self.e.pop(0x8ff8);
        for branch in std::mem::take(&mut self.exits) {
            self.e.patch(branch, epilogue);
        }
        let base = self.e.here();
        self.e.code.append(&mut self.cold.e.code);
        // `into` branches live in the main code, their targets in the cold
        // stubs; `back` the other way round.
        for (branch, target) in std::mem::take(&mut self.cold.into) {
            self.e.patch(branch, base + target);
        }
        for (branch, target) in std::mem::take(&mut self.cold.back) {
            self.e.patch(base + branch, target);
        }
        for branch in std::mem::take(&mut self.cold.exits) {
            self.e.patch(base + branch, epilogue);
        }
        (self.e.code, self.count, self.flagged)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A machine with `words` at `entry`, ready to compile from.
    fn machine(entry: u32, words: &[u32]) -> Psp {
        let mut psp = Psp::new(entry);
        let mut bytes = Vec::new();
        for word in words {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        psp.memory.load(entry, &bytes).expect("RAM takes the code");
        psp
    }

    /// Words that load from the `Cpu` (the register cache's misses).
    fn loads_of(code: &[u32]) -> usize {
        code.iter().filter(|&&w| w & 0xffff_0000 == 0xe594_0000).count()
    }

    const ENTRY: u32 = 0x0880_0000;
    /// addiu $t0, $zero, 5
    const ADDIU: u32 = 0x2408_0005;
    /// addu $t1, $t0, $t0
    const ADDU: u32 = 0x0108_4821;
    /// syscall
    const SYSCALL: u32 = 0x0000_000c;
    /// sw $t0, 0($sp)
    const SW: u32 = 0xafa8_0000;
    /// beq $t0, $t0, +1 (over its slot)
    const BEQ: u32 = 0x1108_0001;
    /// beql $t0, $t0, +1
    const BEQL: u32 = 0x5108_0001;

    #[test]
    fn prologue_and_epilogue() {
        // A SYSCALL ends the block, so only the addiu counts (without it the
        // block would run to MAX_INSNS through the zeroed words after it).
        let psp = machine(ENTRY, &[ADDIU, SYSCALL]);
        let (code, count, flagged) = block(&psp, ENTRY).expect("addiu compiles");
        assert_eq!(code[0], 0xe92d_4ff8, "push {{r3-r11, lr}}");
        assert!(code.contains(&0xe8bd_8ff8), "the block returns with pop {{r3-r11, pc}}");
        assert_eq!((count, flagged), (1, false));
    }

    #[test]
    fn a_written_register_is_not_loaded_again() {
        let psp = machine(ENTRY, &[ADDIU, ADDU, SYSCALL]);
        let (code, count, _) = block(&psp, ENTRY).expect("both compile");
        // $t0 is written back after the first instruction and found in r0
        // for the second; $t1's destination never reads either.
        assert_eq!(loads_of(&code), 0, "no load from the Cpu: {code:08?}");
        assert_eq!(count, 2);
    }

    #[test]
    fn the_block_ends_before_an_unsupported_instruction() {
        // opcode 18: a VFPU scalar move, which the interpreter runs.
        let psp = machine(ENTRY, &[ADDIU, 0x4800_0000, ADDIU]);
        let (code, count, flagged) = block(&psp, ENTRY).expect("addiu compiles");
        assert_eq!((count, flagged), (1, false));
        assert!(code.len() < 32, "nothing after the VFPU word is compiled");
    }

    #[test]
    fn syscall_ends_the_block_before_it() {
        let psp = machine(ENTRY, &[ADDIU, SYSCALL]);
        let (_, count, flagged) = block(&psp, ENTRY).expect("addiu compiles");
        assert_eq!((count, flagged), (1, false), "SYSCALL runs interpreted, alone");
    }

    #[test]
    fn an_unsupported_entry_does_not_compile() {
        let psp = machine(ENTRY, &[0x4800_0000, ADDIU]);
        assert!(block(&psp, ENTRY).is_none());
    }

    #[test]
    fn a_branch_and_its_slot_are_one_block() {
        let psp = machine(ENTRY, &[BEQ, ADDU]);
        let (_, count, flagged) = block(&psp, ENTRY).expect("the pair compiles");
        assert_eq!((count, flagged), (2, false));
    }

    #[test]
    fn a_likely_branch_annuls_its_slot_on_the_exit_path() {
        let psp = machine(ENTRY, &[BEQL, ADDU]);
        let (code, count, flagged) = block(&psp, ENTRY).expect("the pair compiles");
        assert_eq!((count, flagged), (2, false), "taken path: branch + slot");
        // The not-taken exit (branch alone) is a `movw r0, #1` before the slot.
        assert!(code.contains(&0xe3a0_0001), "annul exit with count 1: {code:08?}");
    }

    #[test]
    fn a_branch_whose_slot_would_cross_a_page_does_not_compile() {
        let psp = machine(0x0880_0ffc, &[BEQ]);
        assert!(block(&psp, 0x0880_0ffc).is_none(), "the interpreter runs the branch");
    }

    #[test]
    fn a_store_checks_the_page_versions() {
        let psp = machine(ENTRY, &[SW, SYSCALL]);
        let (code, count, _) = block(&psp, ENTRY).expect("sw compiles");
        assert_eq!(count, 1);
        assert!(
            code.contains(&0xe787_3522),
            "str r3, [r7, r2, lsr #10] (the version write-back): {code:08?}"
        );
    }

    #[test]
    fn the_first_instruction_must_be_one_the_interpreter_runs() {
        // CFC1: read_control through the interpreter, so no block starts here.
        let word = 17 << 26 | 2 << 21 | 8 << 16;
        let psp = machine(ENTRY, &[word]);
        assert!(block(&psp, ENTRY).is_none());
    }
}
