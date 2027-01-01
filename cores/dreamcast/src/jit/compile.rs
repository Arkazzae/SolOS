//! The SH-4 translator: a run of guest instructions into A64 code. The translator is plain Rust that any host can run
//! (it is tested on all of them); only an A64 host can run what it makes.
//!
//! A block starts at a guest address and ends at a branch (with its delay slot), at a guest instruction the
//! translator would rather leave to the interpreter and cannot do in line, or after `LIMIT` instructions. The block is
//! a function `fn(cpu: *mut Sh4, machine: *mut Machine, context: *const Context) -> u64`: it leaves the guest's
//! registers in the `Sh4` and the next guest address in `cpu.pc`, and returns the cycles it ran, one for each guest
//! instruction, as the interpreter counts them.
//!
//! Guest registers live in the `Sh4` and are loaded and stored around each instruction; only the T bit is kept in a
//! host register while the block runs. A load or store of main RAM is done in line when it is aligned and the page
//! holds no translated code; anything else goes through a helper that does what the interpreter would, or, for an
//! unaligned access, leaves the block before the instruction so that the interpreter can raise the exception.
//! Instructions that are not translated are done by the interpreter one at a time through a helper.

use super::a64::*;
use crate::cpu::Sh4;

/// Guest instructions in a block at most.
pub const LIMIT: u32 = 32;

// The host registers a block uses besides its temporaries x0-x15.
const CPU: Reg = 19;
const MACHINE: Reg = 20;
const RAM: Reg = 21;
/// The T bit, 0 or 1, while the block runs; it goes back into SR before the block ends or the interpreter looks.
const T: Reg = 22;
/// A delayed branch's target while its slot runs.
const TARGET: Reg = 23;
/// A table of 64 bytes, by the top six bits of a guest address: 1 where the address is main RAM.
const AREAS: Reg = 24;
/// A table of bytes, one for each 4 KiB page of main RAM: not 0 where translated code was made from the page.
const PAGES: Reg = 25;
/// The cycles the blocks run since the entry may take at most before they give the turn back.
const LIMIT_REG: Reg = 26;
/// The chain table: 16 bytes for each slot (the guest address, then where that block's body is) by a hash of the
/// guest address, kept as the dispatcher keeps its own table.
const CHAIN: Reg = 27;
/// The cycles the blocks have run since the entry.
const USED: Reg = 28;
/// Slots of the chain table.
pub const CHAIN_SLOTS: usize = 1 << 14;

/// Where the fields of the `Sh4` are, in bytes from its start.
#[derive(Clone, Copy, Debug)]
pub struct Offsets {
    pub r: i32,
    pub pc: i32,
    pub pr: i32,
    pub sr: i32,
    pub gbr: i32,
    pub mach: i32,
    pub macl: i32,
}

impl Default for Offsets {
    fn default() -> Offsets {
        Offsets::new()
    }
}

impl Offsets {
    pub fn new() -> Offsets {
        use std::mem::offset_of;
        let o = Offsets {
            r: offset_of!(Sh4, r) as i32,
            pc: offset_of!(Sh4, pc) as i32,
            pr: offset_of!(Sh4, pr) as i32,
            sr: offset_of!(Sh4, sr) as i32,
            gbr: offset_of!(Sh4, gbr) as i32,
            mach: offset_of!(Sh4, mach) as i32,
            macl: offset_of!(Sh4, macl) as i32,
        };
        for v in [o.r + 60, o.pc, o.pr, o.sr, o.gbr, o.mach, o.macl] {
            assert!(v < 4096 * 4, "a field is out of the reach of one load");
        }
        o
    }
}

/// The addresses of the functions a block calls, as numbers.
#[derive(Clone, Copy, Debug, Default)]
pub struct Helpers {
    /// `fn(machine, address, size) -> value`
    pub read: usize,
    /// `fn(machine, address, value, size)`
    pub write: usize,
    /// `fn(machine, address)`: PREF.
    pub pref: usize,
    /// `fn(cpu, machine) -> u32`: one instruction by the interpreter; not 0 when the next instruction is not the one
    /// after it (an exception, a branch, sleep).
    pub interp: usize,
    /// `fn(cpu, machine, opcode, pc, t) -> u32`: one floating-point instruction, with the T bit to put in SR first;
    /// not 0 when it raised an exception.
    pub fpu: usize,
    /// `fn(cpu, machine, opcode, pc, target) -> u32`: the delay slot at `pc` of a branch to `target`, done as the
    /// interpreter does it; not 0 when it raised an exception.
    pub slot: usize,
    /// `fn(cpu, target)`: a delayed branch is under way.
    pub delay: usize,
}

/// What a translated block is, and what it was made from.
#[derive(Clone, Debug)]
pub struct Block {
    pub words: Vec<u32>,
    /// Where in `words` a block that is chained to begins (the entry from Rust sets the frame up first).
    pub body: usize,
    /// Guest instructions in it (the cycles it takes when it runs to its end).
    pub length: u32,
    /// The bytes of main RAM it was made from, as offsets: its instructions.
    pub ranges: Vec<(u32, u32)>,
}

/// The guest's main RAM, for the translator to read code and constants from: the halfword at a guest address, or
/// None where that is not main RAM.
pub type Reader<'a> = &'a dyn Fn(u32) -> Option<u16>;

/// A branch out of the block to a stub at its end.
struct Stub {
    branch: usize,
    pc: u32,
    cycles: u32,
    /// Done in a delay slot: the delayed branch has to be told about before the interpreter takes over.
    delayed: bool,
}

struct Tx<'a> {
    e: Emitter,
    o: &'a Offsets,
    h: &'a Helpers,
    stubs: Vec<Stub>,
    /// Branches to the common end of the block.
    ends: Vec<usize>,
    mem: Reader<'a>,
    ranges: Vec<(u32, u32)>,
    body: usize,
}

/// Whether a guest address is in main RAM through any of the areas the CPU reaches it by.
pub fn is_ram(addr: u32) -> bool {
    matches!(addr >> 26, 0x03 | 0x23 | 0x2B | 0x33)
}

pub fn translate(pc0: u32, mem: Reader, o: &Offsets, h: &Helpers) -> Option<Block> {
    let mut tx = Tx { e: Emitter::default(), o, h, stubs: Vec::new(), ends: Vec::new(), mem, ranges: Vec::new(), body: 0 };
    tx.prologue();
    let mut pc = pc0;
    let mut n = 0u32;
    let mut finished = false;
    while n < LIMIT {
        let Some(op) = mem(pc) else { break };
        let op = op as u32;
        match tx.branch(op, pc, n) {
            Some(Branch::Done(count)) => {
                n += count;
                finished = true;
                break;
            }
            Some(Branch::Declined) => break,
            None => {}
        }
        if tx.native(op, pc, n, false) {
            n += 1;
            pc = pc.wrapping_add(2);
            continue;
        }
        match tx.kind(op) {
            Kind::Interpret => {
                // The floating-point instructions that leave T alone go straight to the FPU; the others (and
                // everything else) through the interpreter's step.
                if op >> 12 == 0xF && !matches!(op & 15, 4 | 5) {
                    tx.fpu(op, pc, n);
                } else {
                    tx.fallback(pc, n);
                }
                n += 1;
                pc = pc.wrapping_add(2);
            }
            Kind::Leave => break,
        }
    }
    if n == 0 && !finished {
        return None;
    }
    if !finished {
        tx.chain_const(pc, n);
    }
    tx.finish();
    // What the block was made from: its instructions, byte for byte.
    let span = (pc0 & 0x00FF_FFFF, (pc0 & 0x00FF_FFFF) + 2 * n.max(1) + 2);
    tx.ranges.push(span);
    Some(Block { words: tx.e.code, body: tx.body, length: n, ranges: tx.ranges })
}

/// What the translator does with an instruction it cannot do in line.
enum Kind {
    /// The interpreter does it, and the block goes on if nothing unusual happened.
    Interpret,
    /// It changes what the block would have to assume (the status register, a mode, a branch of a kind that is not
    /// translated): the block ends before it and the interpreter takes it.
    Leave,
}

enum Branch {
    /// Translated, with its slot: this many guest instructions.
    Done(u32),
    /// A branch whose slot the translator will not do: the block ends before it.
    Declined,
}

impl Tx<'_> {
    // ---- the frame ----

    /// The entry from Rust: the frame, the registers a block keeps, T. A block that is chained to starts after this.
    fn prologue(&mut self) {
        let e = &mut self.e;
        e.stp(19, 20, SP, -96, true);
        e.stp(21, 22, SP, 16, false);
        e.stp(23, 24, SP, 32, false);
        e.stp(25, 26, SP, 48, false);
        e.stp(27, 28, SP, 64, false);
        e.str(X, LR, SP, 80);
        e.mov(X, CPU, 0);
        e.mov(X, MACHINE, 1);
        e.ldp(RAM, AREAS, 2, 0, false);
        e.ldr(X, PAGES, 2, 16);
        e.ldr(X, CHAIN, 2, 24);
        e.mov(X, LIMIT_REG, 3);
        e.mov(X, USED, XZR);
        e.ldr(W, T, CPU, self.o.sr);
        e.alu_imm(Op::And, W, T, T, 1);
        self.body = e.here();
    }

    /// The common end, and the stubs.
    fn finish(&mut self) {
        let stubs = std::mem::take(&mut self.stubs);
        for s in stubs {
            self.e.patch_here(s.branch);
            if s.delayed {
                // CPU.delay = Some(TARGET), as the interpreter has it between a branch and its slot.
                self.e.mov(X, 0, CPU);
                self.e.mov(W, 1, TARGET);
                self.call(self.h.delay);
            }
            self.exit_const(s.pc, s.cycles);
        }
        let end = self.e.here();
        for b in std::mem::take(&mut self.ends) {
            self.e.patch(b, end);
        }
        let e = &mut self.e;
        e.mov(W, 0, USED);
        e.ldr(X, LR, SP, 80);
        e.ldp(27, 28, SP, 64, false);
        e.ldp(25, 26, SP, 48, false);
        e.ldp(23, 24, SP, 32, false);
        e.ldp(21, 22, SP, 16, false);
        e.ldp(19, 20, SP, 96, true);
        e.ret();
    }

    fn call(&mut self, helper: usize) {
        self.e.mov_imm(X, IP0, helper as u64);
        self.e.blr(IP0);
    }

    /// T goes back into SR (the interpreter reads it there).
    fn spill_t(&mut self) {
        let (e, o) = (&mut self.e, self.o);
        e.ldr(W, 1, CPU, o.sr);
        e.bfi(W, 1, T, 0, 1);
        e.str(W, 1, CPU, o.sr);
    }

    /// T comes back from SR (the interpreter may have changed it).
    fn reload_t(&mut self) {
        self.e.ldr(W, T, CPU, self.o.sr);
        self.e.alu_imm(Op::And, W, T, T, 1);
    }

    /// Adds the cycles a block ran to the total.
    fn spend(&mut self, cycles: u32) {
        self.e.alu_imm(Op::Add, X, USED, USED, cycles as u64);
    }

    /// Ends the block going to a known address after `cycles` instructions, for Rust to see.
    fn exit_const(&mut self, pc: u32, cycles: u32) {
        self.e.mov_imm(W, 1, pc as u64);
        self.e.str(W, 1, CPU, self.o.pc);
        self.spill_t();
        self.spend(cycles);
        let b = self.e.b(Cond::Al);
        self.ends.push(b);
    }

    /// Ends the block going to a known address after `cycles` instructions: on to that block if the cycle budget
    /// allows and the table has it, else back to Rust.
    fn chain_const(&mut self, pc: u32, cycles: u32) {
        self.e.mov_imm(W, 1, pc as u64);
        self.chain(cycles);
    }

    /// Ends the block going to the address in a register (not x0, x1), as `chain_const` does.
    fn chain_reg(&mut self, reg: Reg, cycles: u32) {
        self.e.mov(W, 1, reg);
        self.chain(cycles);
    }

    /// The guest address is in w1.
    fn chain(&mut self, cycles: u32) {
        self.spend(cycles);
        self.e.cmp(X, USED, LIMIT_REG);
        let over = self.e.b(Cond::Hs);
        self.e.lsr(W, 2, 1, 1);
        self.e.alu_imm(Op::And, W, 2, 2, (CHAIN_SLOTS - 1) as u64);
        self.e.alu_shifted(Op::Add, X, 2, CHAIN, 2, Shift::Lsl(4));
        self.e.ldr(W, 3, 2, 0);
        self.e.cmp(W, 3, 1);
        let miss = self.e.b(Cond::Ne);
        self.e.ldr(X, 3, 2, 8);
        self.e.br(3);
        self.e.patch_here(over);
        self.e.patch_here(miss);
        self.e.str(W, 1, CPU, self.o.pc);
        self.spill_t();
        let b = self.e.b(Cond::Al);
        self.ends.push(b);
    }

    /// Ends the block with PC and SR already in the `Sh4`.
    fn exit_state(&mut self, cycles: u32) {
        self.spend(cycles);
        let b = self.e.b(Cond::Al);
        self.ends.push(b);
    }

    // ---- guest registers ----

    fn ld(&mut self, host: Reg, guest: u32) {
        self.e.ldr(W, host, CPU, self.o.r + 4 * guest as i32);
    }

    fn st(&mut self, guest: u32, host: Reg) {
        self.e.str(W, host, CPU, self.o.r + 4 * guest as i32);
    }

    // ---- memory ----

    /// A branch to a stub that leaves the block before the instruction at `pc`, `cycles` instructions in.
    fn bail(&mut self, branch: usize, pc: u32, cycles: u32, delayed: bool) {
        self.stubs.push(Stub { branch, pc, cycles, delayed });
    }

    /// Loads `size` bytes from the guest address in w0 into `dest`, sign-extended if `signed`. Clobbers w0-w3 and the
    /// helper's registers.
    fn load(&mut self, size: u32, signed: bool, dest: Reg, pc: u32, k: u32, delayed: bool) {
        if size > 1 {
            self.e.tst_imm(W, 0, size as u64 - 1);
            let b = self.e.b(Cond::Ne);
            self.bail(b, pc, k, delayed);
        }
        self.e.lsr(W, 2, 0, 26);
        self.e.ldrb_reg(3, AREAS, 2);
        let slow = self.e.cbz(false, W, 3);
        self.e.alu_imm(Op::And, W, 2, 0, 0x00FF_FFFF);
        match (size, signed) {
            (4, _) => self.e.ldr_reg(W, dest, RAM, 2),
            (2, false) => self.e.ldrh_reg(dest, RAM, 2),
            (2, true) => self.e.ldrsh_reg(dest, RAM, 2),
            (_, false) => self.e.ldrb_reg(dest, RAM, 2),
            (_, true) => self.e.ldrsb_reg(dest, RAM, 2),
        }
        let done = self.e.b(Cond::Al);
        self.e.patch_here(slow);
        self.e.mov(W, 1, 0);
        self.e.mov(X, 0, MACHINE);
        self.e.mov_imm(W, 2, size as u64);
        self.call(self.h.read);
        match (size, signed) {
            (1, true) => self.e.sxtb(W, 0, 0),
            (2, true) => self.e.sxth(W, 0, 0),
            _ => {}
        }
        if dest != 0 {
            self.e.mov(W, dest, 0);
        }
        self.e.patch_here(done);
    }

    /// Stores the low `size` bytes of w4 at the guest address in w0. Clobbers w0-w3 and the helper's registers.
    fn store(&mut self, size: u32, pc: u32, k: u32, delayed: bool) {
        if size > 1 {
            self.e.tst_imm(W, 0, size as u64 - 1);
            let b = self.e.b(Cond::Ne);
            self.bail(b, pc, k, delayed);
        }
        self.e.lsr(W, 2, 0, 26);
        self.e.ldrb_reg(3, AREAS, 2);
        let slow_area = self.e.cbz(false, W, 3);
        self.e.alu_imm(Op::And, W, 2, 0, 0x00FF_FFFF);
        self.e.lsr(W, 3, 2, 12);
        self.e.ldrb_reg(3, PAGES, 3);
        let slow_page = self.e.cbz(true, W, 3);
        match size {
            4 => self.e.str_reg(W, 4, RAM, 2),
            2 => self.e.strh_reg(4, RAM, 2),
            _ => self.e.strb_reg(4, RAM, 2),
        }
        let done = self.e.b(Cond::Al);
        self.e.patch_here(slow_area);
        self.e.patch_here(slow_page);
        self.e.mov(W, 1, 0);
        self.e.mov(W, 2, 4);
        self.e.mov(X, 0, MACHINE);
        self.e.mov_imm(W, 3, size as u64);
        self.call(self.h.write);
        self.e.patch_here(done);
    }

    // ---- the interpreter ----

    /// One floating-point instruction by the FPU code, between two translated ones.
    fn fpu(&mut self, op: u32, pc: u32, k: u32) {
        self.e.mov(X, 0, CPU);
        self.e.mov(X, 1, MACHINE);
        self.e.mov_imm(W, 2, op as u64);
        self.e.mov_imm(W, 3, pc as u64);
        // T goes along: an exception saves SR, and T is in a register.
        self.e.mov(W, 4, T);
        self.call(self.h.fpu);
        // 0 when it went through; otherwise the CPU is at an exception handler.
        let go_on = self.e.cbz(false, W, 0);
        self.exit_state(k + 1);
        self.e.patch_here(go_on);
    }

    /// One instruction by the interpreter, between two translated ones.
    fn fallback(&mut self, pc: u32, k: u32) {
        self.e.mov_imm(W, 1, pc as u64);
        self.e.str(W, 1, CPU, self.o.pc);
        self.spill_t();
        self.e.mov(X, 0, CPU);
        self.e.mov(X, 1, MACHINE);
        self.call(self.h.interp);
        self.e.mov(W, 5, 0);
        self.reload_t();
        let go_on = self.e.cbz(false, W, 5);
        self.exit_state(k + 1);
        self.e.patch_here(go_on);
    }

    /// The delay slot at `pc` by the interpreter's code, after the delayed branch that came `k` instructions into the
    /// block (its target in TARGET): the instruction runs with the delayed branch under way, and the block goes on to
    /// the target if nothing unusual happened.
    fn slot_by_interpreter(&mut self, op: u32, pc: u32, k: u32) {
        self.spill_t();
        self.e.mov(X, 0, CPU);
        self.e.mov(X, 1, MACHINE);
        self.e.mov_imm(W, 2, op as u64);
        self.e.mov_imm(W, 3, pc as u64);
        self.e.mov(W, 4, TARGET);
        self.call(self.h.slot);
        self.e.mov(W, 5, 0);
        self.reload_t();
        let go_on = self.e.cbz(false, W, 5);
        // An exception: the CPU is at its handler.
        self.exit_state(k + 2);
        self.e.patch_here(go_on);
        self.chain_reg(TARGET, k + 2);
    }

    /// What to do with an instruction `native` declined.
    fn kind(&self, op: u32) -> Kind {
        match op {
            // RTE, SLEEP, LDTLB.
            0x002B | 0x001B | 0x0038 => Kind::Leave,
            // TRAPA.
            _ if op >> 12 == 0xC && (op >> 8) & 15 == 3 => Kind::Leave,
            // LDC Rm,SR and LDC.L @Rm+,SR change the register bank and the privilege.
            _ if op >> 12 == 0x4 && matches!(op & 0xFF, 0x0E | 0x07) => Kind::Leave,
            _ => Kind::Interpret,
        }
    }

    // ---- branches ----

    /// The delayed branches and the conditional ones, with their slots. None if `op` is not a branch.
    fn branch(&mut self, op: u32, pc: u32, k: u32) -> Option<Branch> {
        let n = (op >> 8) & 15;
        let m = (op >> 4) & 15;
        let slot_pc = pc.wrapping_add(2);
        match op >> 12 {
            // BSRF, BRAF, RTS
            0x0 if op & 15 == 0x3 && matches!(m, 0x0 | 0x2) => {
                if !self.slot_ok(slot_pc) {
                    return Some(Branch::Declined);
                }
                self.ld(0, n);
                self.e.mov_imm(W, 1, pc.wrapping_add(4) as u64);
                self.e.alu(Op::Add, W, TARGET, 0, 1);
                if m == 0 {
                    self.e.mov_imm(W, 1, pc.wrapping_add(4) as u64);
                    self.e.str(W, 1, CPU, self.o.pr);
                }
                Some(self.slot(slot_pc, k))
            }
            0x0 if op == 0x000B => {
                if !self.slot_ok(slot_pc) {
                    return Some(Branch::Declined);
                }
                self.e.ldr(W, TARGET, CPU, self.o.pr);
                Some(self.slot(slot_pc, k))
            }
            // JSR, JMP
            0x4 if matches!(op & 0xFF, 0x0B | 0x2B) => {
                if !self.slot_ok(slot_pc) {
                    return Some(Branch::Declined);
                }
                self.ld(TARGET, n);
                if op & 0xFF == 0x0B {
                    self.e.mov_imm(W, 1, pc.wrapping_add(4) as u64);
                    self.e.str(W, 1, CPU, self.o.pr);
                }
                Some(self.slot(slot_pc, k))
            }
            // BRA, BSR
            0xA | 0xB => {
                if !self.slot_ok(slot_pc) {
                    return Some(Branch::Declined);
                }
                let disp = (((op << 20) as i32) >> 19) as u32;
                let target = pc.wrapping_add(4).wrapping_add(disp);
                if op >> 12 == 0xB {
                    self.e.mov_imm(W, 1, pc.wrapping_add(4) as u64);
                    self.e.str(W, 1, CPU, self.o.pr);
                }
                self.e.mov_imm(W, TARGET, target as u64);
                Some(self.slot(slot_pc, k))
            }
            0x8 if matches!(n, 0x9 | 0xB) => {
                // BT, BF: no slot.
                let target = pc.wrapping_add(4).wrapping_add(((op as i8 as i32) << 1) as u32);
                self.e.mov_imm(W, 5, target as u64);
                self.e.mov_imm(W, 6, pc.wrapping_add(2) as u64);
                self.e.cmp_imm(W, T, 0);
                // BT goes when T is set, BF when it is clear.
                self.e.csel(W, 5, 5, 6, if n == 0x9 { Cond::Ne } else { Cond::Eq });
                self.chain_reg(5, k + 1);
                Some(Branch::Done(1))
            }
            0x8 if matches!(n, 0xD | 0xF) => {
                // BT/S, BF/S: the condition is decided before the slot runs.
                if !self.slot_ok(slot_pc) {
                    return Some(Branch::Declined);
                }
                let target = pc.wrapping_add(4).wrapping_add(((op as i8 as i32) << 1) as u32);
                self.e.mov_imm(W, 5, target as u64);
                self.e.mov_imm(W, 6, pc.wrapping_add(4) as u64);
                self.e.cmp_imm(W, T, 0);
                self.e.csel(W, TARGET, 5, 6, if n == 0xD { Cond::Ne } else { Cond::Eq });
                Some(self.slot(slot_pc, k))
            }
            _ => None,
        }
    }

    /// Whether the translator can read the slot (it is in main RAM).
    fn slot_ok(&self, slot_pc: u32) -> bool {
        (self.mem)(slot_pc).is_some()
    }

    /// The delay slot at `slot_pc` of the branch `k` instructions into the block, then the end of the block at TARGET.
    fn slot(&mut self, slot_pc: u32, k: u32) -> Branch {
        let op = (self.mem)(slot_pc).unwrap_or(0) as u32;
        if self.native(op, slot_pc, k + 1, true) {
            self.chain_reg(TARGET, k + 2);
        } else {
            self.slot_by_interpreter(op, slot_pc, k);
        }
        Branch::Done(2)
    }

    // ---- the instructions ----

    fn binary(&mut self, n: u32, m: u32, f: impl FnOnce(&mut Emitter)) {
        self.ld(0, n);
        self.ld(1, m);
        f(&mut self.e);
        self.st(n, 0);
    }

    /// An instruction done in line; false (and nothing emitted) if it is not. In a delay slot the ones that raise an
    /// exception there (branches, PC-relative loads, TRAPA) are not done, and the interpreter shows the exception.
    fn native(&mut self, op: u32, pc: u32, k: u32, in_slot: bool) -> bool {
        let n = (op >> 8) & 15;
        let m = (op >> 4) & 15;
        let o = *self.o;
        match op >> 12 {
            0x0 => match op & 15 {
                0x2 if m == 1 => {
                    self.e.ldr(W, 0, CPU, o.gbr);
                    self.st(n, 0);
                }
                0x3 => match m {
                    0x8 => {
                        self.ld(1, n);
                        self.e.mov(X, 0, MACHINE);
                        self.call(self.h.pref);
                    }
                    0x9..=0xB => {}
                    0xC => {
                        self.ld(0, n);
                        self.ld(4, 0);
                        self.store(4, pc, k, in_slot);
                    }
                    _ => return false,
                },
                0x4..=0x6 => {
                    let size = 1 << ((op & 15) - 4);
                    self.ld(0, n);
                    self.ld(1, 0);
                    self.e.alu(Op::Add, W, 0, 0, 1);
                    self.ld(4, m);
                    self.store(size, pc, k, in_slot);
                }
                0x7 => {
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.mul(W, 0, 0, 1);
                    self.e.str(W, 0, CPU, o.macl);
                }
                0x8 => match m {
                    0 => self.e.mov_imm(W, T, 0),
                    1 => self.e.mov_imm(W, T, 1),
                    2 => {
                        self.e.str(W, WZR, CPU, o.mach);
                        self.e.str(W, WZR, CPU, o.macl);
                    }
                    _ => return false,
                },
                0x9 => match m {
                    0 => {}
                    2 => self.st(n, T),
                    _ => return false,
                },
                0xA => {
                    let field = match m {
                        0 => o.mach,
                        1 => o.macl,
                        2 => o.pr,
                        _ => return false,
                    };
                    self.e.ldr(W, 0, CPU, field);
                    self.st(n, 0);
                }
                0xC..=0xE => {
                    let size = 1 << ((op & 15) - 0xC);
                    self.ld(0, m);
                    self.ld(1, 0);
                    self.e.alu(Op::Add, W, 0, 0, 1);
                    self.load(size, size < 4, 4, pc, k, in_slot);
                    self.st(n, 4);
                }
                _ => return false,
            },
            0x1 => {
                self.ld(0, n);
                self.e.add_signed(W, 0, 0, ((op & 15) << 2) as i64, IP0);
                self.ld(4, m);
                self.store(4, pc, k, in_slot);
            }
            0x2 => match op & 15 {
                0..=2 => {
                    self.ld(0, n);
                    self.ld(4, m);
                    self.store(1 << (op & 15), pc, k, in_slot);
                }
                4..=6 => {
                    let size = 1 << ((op & 15) - 4);
                    self.ld(0, n);
                    self.ld(4, m);
                    self.e.add_signed(W, 0, 0, -(size as i64), IP0);
                    self.store(size, pc, k, in_slot);
                    // The register changes once the store has gone through (a helper clobbers the temporaries, so
                    // it is worked out again).
                    self.ld(0, n);
                    self.e.add_signed(W, 0, 0, -(size as i64), IP0);
                    self.st(n, 0);
                }
                8 => {
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.tst(W, 0, 1);
                    self.e.cset(W, T, Cond::Eq);
                }
                9 => self.binary(n, m, |e| e.alu(Op::And, W, 0, 0, 1)),
                0xA => self.binary(n, m, |e| e.alu(Op::Eor, W, 0, 0, 1)),
                0xB => self.binary(n, m, |e| e.alu(Op::Orr, W, 0, 0, 1)),
                0xD => {
                    // Rn = (Rm << 16) | (Rn >> 16)
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.lsl(W, 1, 1, 16);
                    self.e.alu_shifted(Op::Orr, W, 0, 1, 0, Shift::Lsr(16));
                    self.st(n, 0);
                }
                0xE | 0xF => {
                    self.ld(0, n);
                    self.ld(1, m);
                    if op & 15 == 0xE {
                        self.e.ubfx(W, 0, 0, 0, 16);
                        self.e.ubfx(W, 1, 1, 0, 16);
                    } else {
                        self.e.sxth(W, 0, 0);
                        self.e.sxth(W, 1, 1);
                    }
                    self.e.mul(W, 0, 0, 1);
                    self.e.str(W, 0, CPU, o.macl);
                }
                _ => return false,
            },
            0x3 => match op & 15 {
                0x0 | 0x2 | 0x3 | 0x6 | 0x7 => {
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.cmp(W, 0, 1);
                    let cond = match op & 15 {
                        0x0 => Cond::Eq,
                        0x2 => Cond::Hs,
                        0x3 => Cond::Ge,
                        0x6 => Cond::Hi,
                        _ => Cond::Gt,
                    };
                    self.e.cset(W, T, cond);
                }
                0x5 | 0xD => {
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.mull(op & 15 == 0xD, 2, 0, 1);
                    self.e.str(W, 2, CPU, o.macl);
                    self.e.lsr(X, 2, 2, 32);
                    self.e.str(W, 2, CPU, o.mach);
                }
                0x8 => self.binary(n, m, |e| e.alu(Op::Sub, W, 0, 0, 1)),
                0xC => self.binary(n, m, |e| e.alu(Op::Add, W, 0, 0, 1)),
                0xA => {
                    // SUBC: Rn - Rm - T, T the borrow.
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.alu(Op::Sub, X, 2, 0, 1);
                    self.e.alu(Op::Sub, X, 2, 2, T);
                    self.e.lsr(X, T, 2, 63);
                    self.st(n, 2);
                }
                0xE => {
                    // ADDC: Rn + Rm + T, T the carry.
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.alu(Op::Add, X, 2, 0, 1);
                    self.e.alu(Op::Add, X, 2, 2, T);
                    self.e.lsr(X, T, 2, 32);
                    self.st(n, 2);
                }
                0xB | 0xF => {
                    self.ld(0, n);
                    self.ld(1, m);
                    self.e.alu(if op & 15 == 0xB { Op::Subs } else { Op::Adds }, W, 2, 0, 1);
                    self.e.cset(W, T, Cond::Vs);
                    self.st(n, 2);
                }
                _ => return false,
            },
            0x4 => match op & 0xFF {
                0x00 | 0x20 => {
                    self.ld(0, n);
                    self.e.lsr(W, T, 0, 31);
                    self.e.lsl(W, 0, 0, 1);
                    self.st(n, 0);
                }
                0x01 => {
                    self.ld(0, n);
                    self.e.alu_imm(Op::And, W, T, 0, 1);
                    self.e.lsr(W, 0, 0, 1);
                    self.st(n, 0);
                }
                0x21 => {
                    self.ld(0, n);
                    self.e.alu_imm(Op::And, W, T, 0, 1);
                    self.e.asr(W, 0, 0, 1);
                    self.st(n, 0);
                }
                0x04 => {
                    self.ld(0, n);
                    self.e.lsr(W, T, 0, 31);
                    self.e.ror(W, 0, 0, 31);
                    self.st(n, 0);
                }
                0x05 => {
                    self.ld(0, n);
                    self.e.alu_imm(Op::And, W, T, 0, 1);
                    self.e.ror(W, 0, 0, 1);
                    self.st(n, 0);
                }
                0x24 => {
                    // ROTCL
                    self.ld(0, n);
                    self.e.lsr(W, 2, 0, 31);
                    self.e.lsl(W, 0, 0, 1);
                    self.e.alu(Op::Orr, W, 0, 0, T);
                    self.e.mov(W, T, 2);
                    self.st(n, 0);
                }
                0x25 => {
                    // ROTCR
                    self.ld(0, n);
                    self.e.alu_imm(Op::And, W, 2, 0, 1);
                    self.e.lsr(W, 0, 0, 1);
                    self.e.alu_shifted(Op::Orr, W, 0, 0, T, Shift::Lsl(31));
                    self.e.mov(W, T, 2);
                    self.st(n, 0);
                }
                0x08 | 0x18 | 0x28 => {
                    self.ld(0, n);
                    self.e.lsl(W, 0, 0, [2, 8, 16][(op as usize >> 4 & 3).min(2)]);
                    self.st(n, 0);
                }
                0x09 | 0x19 | 0x29 => {
                    self.ld(0, n);
                    self.e.lsr(W, 0, 0, [2, 8, 16][(op as usize >> 4 & 3).min(2)]);
                    self.st(n, 0);
                }
                0x10 => {
                    self.ld(0, n);
                    self.e.alu_imm(Op::Subs, W, 0, 0, 1);
                    self.e.cset(W, T, Cond::Eq);
                    self.st(n, 0);
                }
                0x11 | 0x15 => {
                    self.ld(0, n);
                    self.e.cmp_imm(W, 0, 0);
                    self.e.cset(W, T, if op & 0xFF == 0x11 { Cond::Ge } else { Cond::Gt });
                }
                // STS.L MACH, MACL, PR,@-Rn
                0x02 | 0x12 | 0x22 => {
                    let field = [o.mach, o.macl, o.pr][(op as usize >> 4) & 3];
                    self.e.ldr(W, 4, CPU, field);
                    self.ld(0, n);
                    self.e.add_signed(W, 0, 0, -4, IP0);
                    self.store(4, pc, k, in_slot);
                    self.ld(0, n);
                    self.e.add_signed(W, 0, 0, -4, IP0);
                    self.st(n, 0);
                }
                // STC.L GBR,@-Rn
                0x13 => {
                    self.e.ldr(W, 4, CPU, o.gbr);
                    self.ld(0, n);
                    self.e.add_signed(W, 0, 0, -4, IP0);
                    self.store(4, pc, k, in_slot);
                    self.ld(0, n);
                    self.e.add_signed(W, 0, 0, -4, IP0);
                    self.st(n, 0);
                }
                // LDS.L @Rm+,MACH / MACL / PR; LDC.L @Rm+,GBR
                0x06 | 0x16 | 0x26 | 0x17 => {
                    let field = match op & 0xFF {
                        0x06 => o.mach,
                        0x16 => o.macl,
                        0x26 => o.pr,
                        _ => o.gbr,
                    };
                    self.ld(0, n);
                    self.load(4, false, 4, pc, k, in_slot);
                    self.ld(0, n);
                    self.e.add_signed(W, 0, 0, 4, IP0);
                    self.st(n, 0);
                    self.e.str(W, 4, CPU, field);
                }
                // LDS Rn,MACH / MACL / PR; LDC Rn,GBR
                0x0A | 0x1A | 0x2A | 0x1E => {
                    let field = match op & 0xFF {
                        0x0A => o.mach,
                        0x1A => o.macl,
                        0x2A => o.pr,
                        _ => o.gbr,
                    };
                    self.ld(0, n);
                    self.e.str(W, 0, CPU, field);
                }
                _ => return false,
            },
            0x5 => {
                self.ld(0, m);
                self.e.add_signed(W, 0, 0, ((op & 15) << 2) as i64, IP0);
                self.load(4, false, 4, pc, k, in_slot);
                self.st(n, 4);
            }
            0x6 => match op & 15 {
                0x0..=0x2 => {
                    let size = 1 << (op & 15);
                    self.ld(0, m);
                    self.load(size, size < 4, 4, pc, k, in_slot);
                    self.st(n, 4);
                }
                0x3 => {
                    self.ld(0, m);
                    self.st(n, 0);
                }
                0x4..=0x6 => {
                    let size = 1 << ((op & 15) - 4);
                    self.ld(0, m);
                    self.load(size, size < 4, 4, pc, k, in_slot);
                    if n != m {
                        self.ld(0, m);
                        self.e.add_signed(W, 0, 0, size as i64, IP0);
                        self.st(m, 0);
                    }
                    self.st(n, 4);
                }
                0x7 => {
                    self.ld(0, m);
                    self.e.alu(Op::Orn, W, 0, WZR, 0);
                    self.st(n, 0);
                }
                0x8 => {
                    // SWAP.B: the low two bytes exchanged.
                    self.ld(0, m);
                    self.e.rev16(1, 0);
                    self.e.bfi(W, 0, 1, 0, 16);
                    self.st(n, 0);
                }
                0x9 => {
                    self.ld(0, m);
                    self.e.ror(W, 0, 0, 16);
                    self.st(n, 0);
                }
                0xA => {
                    // NEGC: 0 - Rm - T, T the borrow.
                    self.ld(1, m);
                    self.e.alu(Op::Sub, X, 2, XZR, 1);
                    self.e.alu(Op::Sub, X, 2, 2, T);
                    self.e.lsr(X, T, 2, 63);
                    self.st(n, 2);
                }
                0xB => {
                    self.ld(0, m);
                    self.e.alu(Op::Sub, W, 0, WZR, 0);
                    self.st(n, 0);
                }
                0xC => {
                    self.ld(0, m);
                    self.e.ubfx(W, 0, 0, 0, 8);
                    self.st(n, 0);
                }
                0xD => {
                    self.ld(0, m);
                    self.e.ubfx(W, 0, 0, 0, 16);
                    self.st(n, 0);
                }
                0xE => {
                    self.ld(0, m);
                    self.e.sxtb(W, 0, 0);
                    self.st(n, 0);
                }
                _ => {
                    self.ld(0, m);
                    self.e.sxth(W, 0, 0);
                    self.st(n, 0);
                }
            },
            0x7 => {
                self.ld(0, n);
                self.e.add_signed(W, 0, 0, op as i8 as i64, IP0);
                self.st(n, 0);
            }
            0x8 => match n {
                0x0 | 0x1 => {
                    let size = 1 << n;
                    self.ld(0, m);
                    self.e.add_signed(W, 0, 0, ((op & 15) * size) as i64, IP0);
                    self.ld(4, 0);
                    self.store(size, pc, k, in_slot);
                }
                0x4 | 0x5 => {
                    let size = 1 << (n - 4);
                    self.ld(0, m);
                    self.e.add_signed(W, 0, 0, ((op & 15) * size) as i64, IP0);
                    self.load(size, true, 4, pc, k, in_slot);
                    self.st(0, 4);
                }
                0x8 => {
                    self.ld(0, 0);
                    self.e.mov_imm(W, 1, op as i8 as i32 as u32 as u64);
                    self.e.cmp(W, 0, 1);
                    self.e.cset(W, T, Cond::Eq);
                }
                _ => return false,
            },
            0x9 | 0xD => {
                if in_slot {
                    return false;
                }
                let (addr, size) = if op >> 12 == 0x9 {
                    (pc.wrapping_add(4).wrapping_add((op & 0xFF) << 1), 2)
                } else {
                    ((pc & !3).wrapping_add(4).wrapping_add((op & 0xFF) << 2), 4)
                };
                if !is_ram(addr) {
                    return false;
                }
                // The constant is read when the instruction runs: programs do keep variables in their literal pools,
                // and a block made from the word's value would be dropped at every write to it.
                self.e.mov_imm(W, 2, (addr & 0x00FF_FFFF) as u64);
                if size == 2 {
                    self.e.ldrsh_reg(4, RAM, 2);
                } else {
                    self.e.ldr_reg(W, 4, RAM, 2);
                }
                self.st(n, 4);
            }
            0xC => match n {
                0x0..=0x2 => {
                    let size = 1 << n;
                    self.e.ldr(W, 0, CPU, o.gbr);
                    self.e.add_signed(W, 0, 0, ((op & 0xFF) * size) as i64, IP0);
                    self.ld(4, 0);
                    self.store(size, pc, k, in_slot);
                }
                0x4..=0x6 => {
                    let size = 1 << (n - 4);
                    self.e.ldr(W, 0, CPU, o.gbr);
                    self.e.add_signed(W, 0, 0, ((op & 0xFF) * size) as i64, IP0);
                    self.load(size, size < 4, 4, pc, k, in_slot);
                    self.st(0, 4);
                }
                0x7 => {
                    if in_slot {
                        return false;
                    }
                    let value = (pc & !3).wrapping_add(4).wrapping_add((op & 0xFF) << 2);
                    self.e.mov_imm(W, 0, value as u64);
                    self.st(0, 0);
                }
                0x8..=0xB => {
                    self.ld(0, 0);
                    self.e.mov_imm(W, 1, (op & 0xFF) as u64);
                    match n {
                        0x8 => {
                            self.e.tst(W, 0, 1);
                            self.e.cset(W, T, Cond::Eq);
                        }
                        0x9 => {
                            self.e.alu(Op::And, W, 0, 0, 1);
                            self.st(0, 0);
                        }
                        0xA => {
                            self.e.alu(Op::Eor, W, 0, 0, 1);
                            self.st(0, 0);
                        }
                        _ => {
                            self.e.alu(Op::Orr, W, 0, 0, 1);
                            self.st(0, 0);
                        }
                    }
                }
                _ => return false,
            },
            0xE => {
                self.e.mov_imm(W, 0, op as i8 as i32 as u32 as u64);
                self.st(n, 0);
            }
            _ => return false,
        }
        true
    }
}
