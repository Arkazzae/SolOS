//! Block compiler for the Allegrex in 64-bit ARM, for a 64-bit host (the Pi
//! 5's 64-bit builds): the same blocks as `compile.rs` makes in 32-bit ARM,
//! decoded by the same code, ending in the same places and returning the
//! same counts, so the dispatcher and the interpreter cannot tell the two
//! apart. One block runs from its first address to a branch and its delay
//! slot together, or until an instruction the compiler leaves to the
//! interpreter, `MAX_INSNS` instructions, a `special` word or a page change.
//!
//! Registers: w0-w3 cache guest registers that are always also written back
//! (memory stays the source of truth, so an exit or a call needs no flush),
//! x19 = `Cpu`, x20 = RAM, x21 = `Memory`, x22 = page versions, x23 = scratch
//! for load results, x24 = `TARGET` (the `pc` an exit commits), x16 and x17
//! for call addresses and large immediates. Faults never build a `CpuError`:
//! the block exits with FLAG set and leaves `pc` at the instruction that
//! faulted, and `plain_run` runs it again in the interpreter, which produces
//! the exact error, side effects and outcome.
//!
//! What differs from the 32-bit one is the instruction set's: no conditional
//! execution (CSEL and CSET instead, and a load and a store around a
//! conditional move), 64-bit HI:LO arithmetic in one register, and a RAM
//! access that needs one range check instead of two, because RAM is a
//! power of two in size and in alignment.
//!
//! Blocks hand over to each other without returning to Rust: a block ends by adding what it ran to
//! `ACC` (w25) and jumping to the dispatch stub at the start of code memory (`stubs`), which looks the
//! next pc up in the hot table (x27, `Hot` entries by pc), checks the page's version and that the
//! successor fits in what is left of the budget (w26), and `br`s into its body past the prologue; a
//! miss leaves through the shared exit, which commits `pc` and returns `ACC`. Only the block Rust
//! calls has a prologue run: it saves x19-x28 and sets the machine, the budget, the hot table and the
//! code base from its seven arguments (x0-x6).

use super::a64::*;
use super::arm::Cond as ArmCond;
use super::compile::{load_kind, Acc, BKind, ImmOp, Ins, Kind, RegOp, ShiftOp, MAX_INSNS};
use super::{divide, fpu_execute, load_slow, store_slow, FLAG};
use crate::cpu::{self, Cpu};
use crate::fpu::{Fpu, CONDITION};
use crate::memory;
use crate::Psp;
use std::mem::offset_of;

/// Words of prologue: the frame, the argument moves, the count and the zeroed r0.
pub const PROLOGUE: usize = 15;
/// The frame: the frame record and the six callee-saved registers.
const FRAME: i32 = 96;

const RAM_BASE: u32 = memory::RAM_BASE;
const RAM_SIZE: u32 = memory::RAM_SIZE as u32;
// The one-compare range check below needs RAM to be a power of two in size,
// aligned to its own size.
const _: () = assert!(RAM_SIZE.is_power_of_two() && RAM_BASE.is_multiple_of(RAM_SIZE));
/// Addresses are mirrored in the top two bits (cached, uncached, kernel).
const MIRROR_MASK: u32 = 0x3fff_ffff;
/// The bits of a RAM offset above RAM's size: set, the address is not RAM.
const OUTSIDE: u32 = !(RAM_SIZE - 1);

// Machine registers the prologue fixes for the block's whole length.
const CPU: Reg = 19;
const RAM: Reg = 20;
const MEM: Reg = 21;
const PAGES: Reg = 22;
const SPARE: Reg = 23;
const TARGET: Reg = 24;
/// What the blocks of one call have run so far (a w register), the budget they may not pass, the hot
/// table and the code memory's base.
const ACC: Reg = 25;
const LIMIT: Reg = 26;
const HOT: Reg = 27;
const CODE: Reg = 28;

/// The words of a `Hot` entry the dispatch stub reads (jit/mod.rs lays them out, 32 bytes apiece).
const HOT_PC: i32 = 0;
const HOT_CODE: i32 = 4;
const HOT_NEED: i32 = 8;
const HOT_PAGE: i32 = 12;
const HOT_VERSION: i32 = 16;
/// Slots in the hot table.
const HOT_SLOTS: u32 = super::HOT_SLOTS as u32;

const X0: Reg = 0;
const X1: Reg = 1;
const X2: Reg = 2;
const X3: Reg = 3;
const X4: Reg = 4;
const X5: Reg = 5;
const X6: Reg = 6;

// Offsets into `Cpu` and `Memory`, through `offset_of!` so the layout can
// never drift from the interpreter's.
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

/// The A64 condition for an A32 one (the decoder speaks A32's; the numbers
/// are the same in both instruction sets, but the types differ).
fn cond(c: ArmCond) -> Cond {
    match c {
        ArmCond::Eq => Cond::Eq,
        ArmCond::Ne => Cond::Ne,
        ArmCond::Lt => Cond::Lt,
        ArmCond::Ge => Cond::Ge,
        ArmCond::Le => Cond::Le,
        ArmCond::Gt => Cond::Gt,
        other => unreachable!("the decoder makes no {other:?} branch"),
    }
}

/// The shared stubs at the start of code memory, which every block's exits jump to. Offsets in words.
pub const STUB_DISPATCH: usize = 0;
pub const STUB_EXIT: usize = 19;
pub const STUB_EXIT_FLAGGED: usize = 20;
pub const STUB_WORDS: usize = 32;

/// The dispatch stub, then the exit stubs, padded to `STUB_WORDS`: the dispatch finds the block at
/// `TARGET` in the hot table and enters its body, or falls into the exit; the exit commits `TARGET`
/// as `pc` (the word after it as `next_pc`, no delay slot) and returns `ACC`; the flagged exit
/// returns w0, which its caller set.
pub fn stubs() -> Vec<u32> {
    let mut e = Emitter::default();
    e.lsr(X0, TARGET, 2);
    assert!(e.logical(Op::And, X0, X0, HOT_SLOTS - 1));
    e.add_x_lsl(X0, HOT, X0, 5);
    e.ldr(X1, X0, HOT_PC);
    e.cmp(X1, TARGET);
    let miss_pc = e.b(Cond::Ne);
    e.ldr(X2, X0, HOT_CODE);
    e.ldr(X3, X0, HOT_NEED);
    e.ldr(X4, X0, HOT_PAGE);
    e.ldr(X5, X0, HOT_VERSION);
    e.ldr_uxtw_scaled(X6, PAGES, X4);
    e.cmp(X6, X5);
    let miss_version = e.b(Cond::Ne);
    e.alu(Op::Add, X3, ACC, X3);
    e.cmp(X3, LIMIT);
    let miss_budget = e.b(Cond::Hi);
    e.add_uxtw(X2, CODE, X2, 2);
    e.add_x_imm(X2, X2, 4 * PROLOGUE as u32);
    e.br(X2);
    assert_eq!(e.here(), STUB_EXIT);
    e.mov(X0, ACC);
    assert_eq!(e.here(), STUB_EXIT_FLAGGED);
    e.str(TARGET, CPU, PC);
    e.add_imm(X1, TARGET, 4, X2);
    e.str(X1, CPU, NEXT_PC);
    e.strb(ZR, CPU, DS);
    e.ldp(27, 28, 80, false);
    e.ldp(25, 26, 64, false);
    e.ldp(23, 24, 48, false);
    e.ldp(21, 22, 32, false);
    e.ldp(19, 20, 16, false);
    e.ldp(FP, LR, FRAME, true);
    e.ret();
    for miss in [miss_pc, miss_version, miss_budget] {
        e.patch(miss, STUB_EXIT);
    }
    while e.here() < STUB_WORDS {
        e.emit(0xd503_201f); // nop
    }
    assert_eq!(e.here(), STUB_WORDS);
    e.code
}

/// Compiles the block starting at `pc`, or None when `pc` is not ours: a
/// delay slot, a `special` word, or an instruction the interpreter runs.
/// `base` is the word offset in code memory the block will be placed at: its jumps to the stubs are
/// relative.
pub fn block(psp: &Psp, pc: u32, base: usize) -> Option<Block> {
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
    let mut c = Compiler::new(psp, base);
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

/// The out-of-line stubs of one block.
#[derive(Default)]
struct Cold {
    e: Emitter,
    /// (branch in the main code, its target here).
    into: Vec<(usize, usize)>,
    /// (branch here, its target in the main code).
    back: Vec<(usize, usize)>,
    /// Branches here to the dispatch stub, and to the flagged exit.
    exits: Vec<usize>,
    flag_exits: Vec<usize>,
}

struct Compiler<'a> {
    e: Emitter,
    /// Guest register n held by w`slot`, while `e.written`'s bit is clear (any
    /// emitted write invalidates the claim).
    known: [Option<u32>; 4],
    /// Branches in the main code to the dispatch stub, and to the flagged exit.
    exits: Vec<usize>,
    flag_exits: Vec<usize>,
    cold: Cold,
    in_cold: bool,
    count: u32,
    flagged: bool,
    psp: &'a Psp,
    /// The word offset in code memory this block is placed at.
    base: usize,
}

impl<'a> Compiler<'a> {
    fn new(psp: &'a Psp, base: usize) -> Self {
        let mut e = Emitter::default();
        e.stp(FP, LR, -FRAME, true);
        e.stp(19, 20, 16, false);
        e.stp(21, 22, 32, false);
        e.stp(23, 24, 48, false);
        e.stp(25, 26, 64, false);
        e.stp(27, 28, 80, false);
        e.mov_x(CPU, X0);
        e.mov_x(RAM, X1);
        e.mov_x(MEM, X2);
        e.mov_x(PAGES, X3);
        e.mov(LIMIT, X4);
        e.mov_x(HOT, X5);
        e.mov_x(CODE, X6);
        e.mov_imm(ACC, 0);
        // The interpreter zeroes r0 before every step; memory's copy of it
        // must read as zero too, whatever a forced step left there.
        e.str(ZR, CPU, reg(0));
        debug_assert_eq!(e.here(), PROLOGUE, "the prologue is the shape this file documents");
        Self {
            e,
            known: [None; 4],
            exits: Vec::new(),
            flag_exits: Vec::new(),
            cold: Cold::default(),
            in_cold: false,
            count: 0,
            flagged: false,
            psp,
            base,
        }
    }

    // --- the register cache ---------------------------------------------

    /// Which of w0-w3 holds guest register `n` right now.
    fn remembered(&self, n: u32) -> Option<Reg> {
        (0..4)
            .find(|&slot| self.known[slot as usize] == Some(n) && self.e.written & (1 << slot) == 0)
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
            None if n == 0 => self.e.mov(arm, ZR),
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
        self.e.mov_imm_x(X16, function as u64);
        self.e.blr(X16);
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
        // Whatever the stub did to w0-w3 and the call scratch registers, the
        // main code's claims are only safe if it reloads them: memory has the
        // current values.
        self.e.written |= CALL_CLOBBERS;
    }

    /// A jump back into the main code from a stub.
    fn back_to(&mut self, target: usize) {
        let branch = self.e.b(Cond::Al);
        self.cold.back.push((branch, target));
    }

    /// What this block ran added to the count, and a jump to the dispatch stub (TARGET is the next
    /// pc); with FLAG in `count`, the total in w0 with FLAG and a jump to the flagged exit instead.
    fn exit(&mut self, count: u32) {
        let n = count & !FLAG;
        let site = if count & FLAG != 0 {
            assert!(self.e.alu_imm(Op::Add, X0, ACC, n));
            assert!(self.e.logical(Op::Orr, X0, X0, FLAG));
            self.e.b(Cond::Al)
        } else {
            assert!(self.e.alu_imm(Op::Add, ACC, ACC, n));
            self.e.b(Cond::Al)
        };
        let flagged = count & FLAG != 0;
        let list = match (self.in_cold, flagged) {
            (false, false) => &mut self.exits,
            (false, true) => &mut self.flag_exits,
            (true, false) => &mut self.cold.exits,
            (true, true) => &mut self.cold.flag_exits,
        };
        list.push(site);
    }

    /// Restores the callee-saved registers and returns (w0 is the result).
    fn leave(&mut self) {
        self.e.ldp(27, 28, 80, false);
        self.e.ldp(25, 26, 64, false);
        self.e.ldp(23, 24, 48, false);
        self.e.ldp(21, 22, 32, false);
        self.e.ldp(19, 20, 16, false);
        self.e.ldp(FP, LR, FRAME, true);
        self.e.ret();
    }

    /// An exit that commits the delay slot's state itself: `pc` at the slot,
    /// `next_pc` at the branch's target, flag set, and out.
    fn slot_exit(&mut self, slot_pc: u32, count: u32, flag: bool) {
        if flag {
            self.flagged = true;
        }
        self.e.mov_imm(X1, slot_pc);
        self.e.str(X1, CPU, PC);
        self.e.str(TARGET, CPU, NEXT_PC);
        self.e.mov_imm(X1, 1);
        self.e.strb(X1, CPU, DS);
        assert!(self.e.alu_imm(Op::Add, X0, ACC, count));
        if flag {
            assert!(self.e.logical(Op::Orr, X0, X0, FLAG));
        }
        self.leave();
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
                self.load_reg(X0, ins.rt);
                // Amount 0 leaves the value alone; the instructions' immediate
                // forms are 1-31.
                if ins.sa != 0 {
                    match op {
                        ShiftOp::Lsl => self.e.lsl(X0, X0, ins.sa),
                        ShiftOp::Lsr => self.e.lsr(X0, X0, ins.sa),
                        ShiftOp::Asr => self.e.asr(X0, X0, ins.sa),
                        ShiftOp::Ror => self.e.ror(X0, X0, ins.sa),
                    }
                }
                self.store_reg(X0, ins.rd);
            }
            Kind::ShiftReg { op } => {
                self.load_reg(X0, ins.rt);
                self.load_reg(X1, ins.rs);
                // The variable shifts use the low five bits already.
                match op {
                    ShiftOp::Lsl => self.e.lslv(X0, X0, X1),
                    ShiftOp::Lsr => self.e.lsrv(X0, X0, X1),
                    ShiftOp::Asr => self.e.asrv(X0, X0, X1),
                    ShiftOp::Ror => self.e.rorv(X0, X0, X1),
                }
                self.store_reg(X0, ins.rd);
            }
            Kind::AluReg { op } => self.alu_reg(op, ins, pc, delay),
            Kind::AluImm { op } => self.alu_imm(op, ins, pc, delay),
            Kind::Lui => {
                self.e.mov_imm(X0, ins.imm << 16);
                self.store_reg(X0, ins.rt);
            }
            Kind::MovCond { set } => {
                if ins.rd != 0 {
                    // MOVZ moves when rt is zero, MOVN when it is not. The old
                    // rd comes from memory, which is always current, and goes
                    // back unless the condition holds; the register is then
                    // forgotten and re-read, never assumed.
                    self.load_reg(X0, ins.rs);
                    self.load_reg(X1, ins.rt);
                    self.e.ldr(X2, CPU, reg(ins.rd));
                    self.e.cmp_imm(X1, 0, X3);
                    self.e.csel(X2, X0, X2, if set { Cond::Ne } else { Cond::Eq });
                    self.e.str(X2, CPU, reg(ins.rd));
                    self.forget(ins.rd);
                }
            }
            Kind::HiLo { set, hi } => {
                let field = if hi { HI } else { LO };
                if set {
                    self.load_reg(X0, ins.rs);
                    self.e.str(X0, CPU, field);
                } else {
                    self.e.ldr(X0, CPU, field);
                    self.store_reg(X0, ins.rd);
                }
            }
            Kind::Clz { clo } => {
                self.load_reg(X0, ins.rs);
                if clo {
                    // CLO = CLZ(~x).
                    self.e.mvn(X0, X0);
                }
                self.e.clz(X0, X0);
                self.store_reg(X0, ins.rd);
            }
            Kind::Mul { acc, signed } => {
                self.load_reg(X2, ins.rs);
                self.load_reg(X3, ins.rt);
                self.e.mull(signed, X0, X2, X3);
                if acc != Acc::None {
                    // HI:LO as one 64-bit value, which wraps as the interpreter's does.
                    self.e.ldr(X2, CPU, LO);
                    self.e.ldr(X3, CPU, HI);
                    self.e.orr_x_lsl32(X2, X2, X3);
                    match acc {
                        // product + HI:LO, and previous - product for MSUB.
                        Acc::Add => self.e.alu_x(Op::Add, X0, X0, X2),
                        Acc::Sub => self.e.alu_x(Op::Sub, X0, X2, X0),
                        Acc::None => unreachable!("guarded above"),
                    }
                }
                self.e.str(X0, CPU, LO);
                self.e.lsr_x(X1, X0, 32);
                self.e.str(X1, CPU, HI);
            }
            Kind::Div { signed } => {
                // The helper reproduces the interpreter's HI/LO edge cases
                // (division by zero, MIN / -1) exactly.
                self.load_reg(X1, ins.rs);
                self.load_reg(X2, ins.rt);
                self.e.mov_x(X0, CPU);
                self.e.mov_imm(X3, u32::from(signed));
                self.call(divide as usize);
            }
            Kind::MaxMin { max } => {
                self.load_reg(X0, ins.rs);
                self.load_reg(X1, ins.rt);
                self.e.cmp(X0, X1);
                self.e.csel(X2, X0, X1, if max { Cond::Ge } else { Cond::Le });
                self.store_reg(X2, ins.rd);
            }
            Kind::Ext => {
                // rt = (rs >> sa) & low (rd + 1) bits.
                self.load_reg(X0, ins.rs);
                self.e.ubfx(X0, X0, ins.sa, ins.rd + 1);
                self.store_reg(X0, ins.rt);
            }
            Kind::Ins => {
                // rt's bits sa..=rd = rs's low (rd - sa + 1) bits.
                self.load_reg(X0, ins.rs);
                self.load_reg(X1, ins.rt);
                self.e.bfi(X1, X0, ins.sa, ins.rd - ins.sa + 1);
                self.store_reg(X1, ins.rt);
            }
            Kind::Bshfl => {
                self.load_reg(X0, ins.rt);
                match ins.sa {
                    // The interpreter's ByteSwap, by sa: WSBH, then SEB/SEH,
                    // with RBIT as the catch-all it uses.
                    0..=15 if ins.sa & 1 == 0 => self.e.rev16(X1, X0),
                    0..=15 => self.e.rev(X1, X0),
                    16..=19 => self.e.sxtb(X1, X0),
                    24..=27 => self.e.sxth(X1, X0),
                    _ => self.e.rbit(X1, X0),
                }
                self.store_reg(X1, ins.rd);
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
                    self.load_reg(X0, ins.rt);
                    self.e.str(X0, CPU, FPU_R + 4 * ins.rd as i32);
                } else {
                    self.e.ldr(X0, CPU, FPU_R + 4 * ins.rd as i32);
                    self.store_reg(X0, ins.rt);
                }
            }
            Kind::FpuOp => {
                // The interpreter's own Fpu computes flags and results; a
                // nonzero return ends the block for a re-run that raises the
                // exact FloatingPoint error.
                self.e.mov_x(X0, CPU);
                self.e.mov_imm(X1, ins.word);
                self.call(fpu_execute as usize);
                let from = self.e.cbz(true, X0);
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
        self.load_reg(X0, ins.rs);
        self.load_reg(X1, ins.rt);
        match op {
            Add => {
                self.e.alu(Op::Adds, X0, X0, X1);
                self.overflow(pc, delay);
            }
            Sub => {
                self.e.alu(Op::Subs, X0, X0, X1);
                self.overflow(pc, delay);
            }
            Addu => self.e.alu(Op::Add, X0, X0, X1),
            Subu => self.e.alu(Op::Sub, X0, X0, X1),
            And => self.e.alu(Op::And, X0, X0, X1),
            Or => self.e.alu(Op::Orr, X0, X0, X1),
            Xor => self.e.alu(Op::Eor, X0, X0, X1),
            Nor => {
                self.e.alu(Op::Orr, X0, X0, X1);
                self.e.mvn(X0, X0);
            }
            Slt => {
                self.e.cmp(X0, X1);
                self.e.cset(X0, Cond::Lt);
            }
            Sltu => {
                self.e.cmp(X0, X1);
                self.e.cset(X0, Cond::Lo);
            }
        }
        // The trap paths branch away before rd is committed.
        self.store_reg(X0, ins.rd);
    }

    fn alu_imm(&mut self, op: ImmOp, ins: &Ins, pc: u32, delay: bool) {
        use ImmOp::*;
        self.load_reg(X0, ins.rs);
        match op {
            Add => {
                // The sign-extended immediate may not encode; through w1.
                self.e.mov_imm(X1, ins.simm);
                self.e.alu(Op::Adds, X0, X0, X1);
                self.overflow(pc, delay);
            }
            Addu => self.e.add_imm(X0, X0, ins.simm, X1),
            Slt => {
                // Compared against the sign-extended immediate, unsigned for
                // SLTIU (as the interpreter's `a < signed_immediate`).
                self.e.mov_imm(X1, ins.simm);
                self.e.cmp(X0, X1);
                self.e.cset(X0, Cond::Lt);
            }
            Sltu => {
                self.e.mov_imm(X1, ins.simm);
                self.e.cmp(X0, X1);
                self.e.cset(X0, Cond::Lo);
            }
            // ANDI/ORI/XORI take the immediate zero-extended.
            And | Or | Xor => {
                let (alu, imm) = match op {
                    And => (Op::And, ins.imm),
                    Or => (Op::Orr, ins.imm),
                    _ => (Op::Eor, ins.imm),
                };
                if !self.e.logical(alu, X0, X0, imm) {
                    self.e.mov_imm(X1, imm);
                    self.e.alu(alu, X0, X0, X1);
                }
            }
        }
        self.store_reg(X0, ins.rt);
    }

    // --- memory ---------------------------------------------------------

    /// w0 = the effective address (rs + sign-extended immediate).
    fn address(&mut self, ins: &Ins) {
        self.load_reg(X0, ins.rs);
        self.e.add_imm(X0, X0, ins.simm, X1);
    }

    /// The checks before a RAM access at w0: alignment, then w1 = the offset
    /// in RAM, or a branch (collected in `from`) to the slow path. An aligned
    /// access that starts inside RAM ends inside it.
    fn ram_offset(&mut self, width: u8, from: &mut Vec<usize>) {
        if width > 1 {
            self.e.tst_imm(X0, u32::from(width - 1));
            from.push(self.e.b(Cond::Ne));
        }
        assert!(self.e.logical(Op::And, X1, X0, MIRROR_MASK));
        assert!(self.e.logical(Op::Eor, X1, X1, RAM_BASE));
        self.e.tst_imm(X1, OUTSIDE);
        from.push(self.e.b(Cond::Ne));
    }

    fn load(&mut self, ins: &Ins, width: u8, signed: bool, fpu: bool, pc: u32, delay: bool) {
        self.address(ins);
        let mut from = Vec::new();
        self.ram_offset(width, &mut from);
        // The result lands in x23: it is never a cached guest register, so no
        // claim can go stale around it.
        match (width, signed) {
            (1, true) => self.e.ldrsb_uxtw(SPARE, RAM, X1),
            (1, false) => self.e.ldrb_uxtw(SPARE, RAM, X1),
            (2, true) => self.e.ldrsh_uxtw(SPARE, RAM, X1),
            (2, false) => self.e.ldrh_uxtw(SPARE, RAM, X1),
            _ => self.e.ldr_uxtw(SPARE, RAM, X1),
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
            c.e.mov(X1, X0);
            c.e.mov_x(X0, MEM);
            c.e.mov_imm(X2, kind);
            c.call(load_slow as usize);
            // Status in w0 (0 = a value), the value in the upper half.
            let failed = c.e.cbz(true, X0);
            c.e.lsr_x(SPARE, X0, 32);
            c.back_to(done);
            c.e.patch_here(failed);
            c.fault_inline(pc, delay);
        });
    }

    fn store(&mut self, ins: &Ins, width: u8, fpu: bool, pc: u32, delay: bool) {
        self.address(ins);
        if fpu {
            self.e.ldr(X2, CPU, FPU_R + 4 * ins.rt as i32);
        } else {
            self.load_reg(X2, ins.rt);
        }
        let mut from = Vec::new();
        self.ram_offset(width, &mut from);
        match width {
            1 => self.e.strb_uxtw(X2, RAM, X1),
            2 => self.e.strh_uxtw(X2, RAM, X1),
            _ => self.e.str_uxtw(X2, RAM, X1),
        }
        // Every guest store advances the write generation, as `write_u*` do.
        self.e.ldr_x(X2, MEM, GEN);
        self.e.add_x_imm(X2, X2, 1);
        self.e.str_x(X2, MEM, GEN);
        // Then the page version, exactly as `bump_pages` does: only pages
        // that hold code have one, and only they are checked. x2 points at
        // the version word, and w3 holds it.
        self.e.lsr(X2, X1, 12);
        self.e.add_uxtw(X2, PAGES, X2, 2);
        self.e.ldr(X3, X2, 0);
        let version = self.e.cbz(true, X3);
        let done = self.e.here();
        let kind = if width == 1 { 0 } else if width == 2 { 1 } else { 2 };
        // The slow path only succeeds outside RAM (RAM in range is fast,
        // unaligned RAM fails in the helper), so it needs no version bump of
        // its own; a `Memory` write bumps the generation by itself.
        self.out_of_line(&from, |c| {
            c.e.mov(X1, X0);
            c.e.mov_x(X0, MEM);
            c.e.mov_imm(X3, kind);
            c.call(store_slow as usize);
            let failed = c.e.cbz(true, X0);
            c.back_to(done);
            c.e.patch_here(failed);
            c.fault_inline(pc, delay);
        });
        self.out_of_line(&[version], |c| {
            // A version at all means this word is code the write just
            // changed: bump it (as `bump_pages` does) and, outside a delay
            // slot, end the block so the next instruction is looked up fresh.
            assert!(c.e.alu_imm(Op::Add, X3, X3, 1));
            c.e.str(X3, X2, 0);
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
                assert!(self.e.logical(Op::And, TARGET, TARGET, !3));
                if link {
                    self.link(ins.rd, pc);
                }
                if self.slot(pc) {
                    self.end_branch();
                }
            }
            Kind::Branch { cond: condition, b, likely, link } => {
                match b {
                    BKind::Regimm => {
                        self.load_reg(X0, ins.rs);
                        self.e.cmp_imm(X0, 0, X1);
                    }
                    BKind::Cmp if matches!(condition, ArmCond::Le | ArmCond::Gt) => {
                        self.load_reg(X0, ins.rs);
                        self.e.cmp_imm(X0, 0, X1);
                    }
                    BKind::Cmp => {
                        self.load_reg(X0, ins.rs);
                        self.load_reg(X1, ins.rt);
                        self.e.cmp(X0, X1);
                    }
                    BKind::Fpu => {
                        self.e.ldr(X0, CPU, FCR31);
                        self.e.tst_imm(X0, CONDITION);
                    }
                }
                if link {
                    self.link(31, pc);
                }
                let condition = cond(condition);
                let taken = pc.wrapping_add(4).wrapping_add(ins.simm << 2);
                // TARGET is the not-taken continuation (pc + 8: past the
                // slot), replaced with the target when the flags agree.
                self.e.mov_imm(TARGET, pc.wrapping_add(8));
                self.e.mov_imm(X17, taken);
                self.e.csel(TARGET, X17, TARGET, condition);
                if likely {
                    // Not taken: the branch alone retires and the slot is
                    // annulled (pc = pc + 8). Taken: the slot runs.
                    let to_slot = self.e.b(condition);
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
            self.e.mov_imm(X0, pc.wrapping_add(8));
            self.store_reg(X0, rd);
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
    /// the count in w0, ready for the epilogue this falls into.
    fn end(&mut self, at: u32) {
        self.e.mov_imm(TARGET, at);
        self.exit(self.count);
    }

    /// Appends the code out of line and points every exit at the stubs.
    fn finish(mut self) -> Block {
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
        // A jump to a stub: the stubs' offset in code memory less this block's, as a target in this
        // block's own numbering (negative as an index, which `patch` takes as the signed distance).
        let to = |stub: usize| (stub as i64 - self.base as i64) as usize;
        for (list, offset, stub) in [
            (std::mem::take(&mut self.exits), 0, STUB_DISPATCH),
            (std::mem::take(&mut self.flag_exits), 0, STUB_EXIT_FLAGGED),
            (std::mem::take(&mut self.cold.exits), base, STUB_DISPATCH),
            (std::mem::take(&mut self.cold.flag_exits), base, STUB_EXIT_FLAGGED),
        ] {
            for branch in list {
                self.e.patch(offset + branch, to(stub));
            }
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
        // A SYSCALL ends the block, so only the addiu counts.
        let psp = machine(ENTRY, &[ADDIU, SYSCALL]);
        let (code, count, flagged) = block(&psp, ENTRY, 4096).expect("addiu compiles");
        assert_eq!(code[0], 0xa9ba_7bfd, "stp x29, x30, [sp, #-96]!");
        // str wzr, [x19, #guest r0]: the prologue's last word zeroes memory's r0.
        assert_eq!(code[PROLOGUE - 1] & 0xffc0_03ff, 0xb900_027f, "str wzr, [x19, ...]");
        // The block hands on to the dispatch stub (a `b` 4096 + index words back to word 0) rather
        // than returning itself.
        let last = code.len() - 1;
        let to_stub = 0x1400_0000u32 | (STUB_DISPATCH as i64 - 4096 - last as i64) as u32 & 0x03ff_ffff;
        assert_eq!(code[last], to_stub, "the block ends with a jump to the dispatch stub");
        assert!(!code.contains(&0xd65f_03c0), "no ret of its own");
        assert_eq!((count, flagged), (1, false));
    }

    #[test]
    fn the_stubs_have_the_documented_layout() {
        let words = stubs();
        assert_eq!(words.len(), STUB_WORDS);
        // mov w0, w25: the exit returns what has run.
        assert_eq!(words[STUB_EXIT], 0x2a19_03e0);
        // br x2: the dispatch enters the successor's body.
        assert_eq!(words[STUB_EXIT - 1], 0xd61f_0040);
        assert_eq!(words[STUB_WORDS - 1], 0xd503_201f);
        assert_eq!(words.iter().filter(|&&w| w == 0xd65f_03c0).count(), 1, "one ret");
    }

    #[test]
    fn a_written_register_is_not_loaded_again() {
        let psp = machine(ENTRY, &[ADDIU, ADDU, SYSCALL]);
        let (code, count, _) = block(&psp, ENTRY, 4096).expect("both compile");
        // $t0 is written back after the first instruction and found in w0
        // for the second; $t1's destination never reads either.
        let loads = code.iter().filter(|&&w| w & 0xffc0_03e0 == 0xb940_0260).count();
        assert_eq!(loads, 0, "no load from the Cpu: {code:08x?}");
        assert_eq!(count, 2);
    }

    #[test]
    fn the_block_ends_before_an_unsupported_instruction() {
        // opcode 18: a VFPU scalar move, which the interpreter runs.
        let psp = machine(ENTRY, &[ADDIU, 0x4800_0000, ADDIU]);
        let (code, count, flagged) = block(&psp, ENTRY, 4096).expect("addiu compiles");
        assert_eq!((count, flagged), (1, false));
        assert!(code.len() < 40, "nothing after the VFPU word is compiled");
    }

    #[test]
    fn an_unsupported_entry_does_not_compile() {
        let psp = machine(ENTRY, &[0x4800_0000, ADDIU]);
        assert!(block(&psp, ENTRY, 4096).is_none());
    }

    #[test]
    fn a_branch_and_its_slot_are_one_block() {
        let psp = machine(ENTRY, &[BEQ, ADDU]);
        let (_, count, flagged) = block(&psp, ENTRY, 4096).expect("the pair compiles");
        assert_eq!((count, flagged), (2, false));
        let psp = machine(ENTRY, &[BEQL, ADDU]);
        let (_, count, flagged) = block(&psp, ENTRY, 4096).expect("the likely pair compiles");
        assert_eq!((count, flagged), (2, false), "taken path: branch + slot");
    }

    #[test]
    fn a_branch_whose_slot_would_cross_a_page_does_not_compile() {
        let psp = machine(0x0880_0ffc, &[BEQ]);
        assert!(block(&psp, 0x0880_0ffc, 4096).is_none(), "the interpreter runs the branch");
    }

    #[test]
    fn a_store_counts_and_checks_the_page_version() {
        let psp = machine(ENTRY, &[SW, SYSCALL]);
        let (code, count, _) = block(&psp, ENTRY, 4096).expect("sw compiles");
        assert_eq!(count, 1);
        // add x2, x22, w2, uxtw #2 (the address of the version word).
        assert!(code.contains(&0x8b22_4ac2), "the version word's address: {code:08x?}");
    }

    #[test]
    fn a_slot_the_compiler_leaves_alone_is_a_flagged_exit() {
        // jr $ra with a SYSCALL in its slot: the interpreter takes the slot.
        let psp = machine(ENTRY, &[0x03e0_0008, SYSCALL]);
        let (_, count, flagged) = block(&psp, ENTRY, 4096).expect("the jump compiles");
        assert_eq!((count, flagged), (1, true));
    }
}
