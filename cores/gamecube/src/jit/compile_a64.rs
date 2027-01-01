//! Gekko instructions translated to A64, for a 64-bit host (the TrimUI Smart Pro's game host,
//! the Pi 5's 64-bit builds), as compile.rs does to A32: the same blocks with the same exits, the
//! same instructions left to the interpreter and the same results.
//!
//! The code takes the CPU's registers in memory: x19 holds the `Cpu`, x20 the RAM's base, x21
//! the `State` a run shares with the host, x22 the FPU; w24 counts the slice's clocks (the
//! machine's lag), w25 the instructions left in the budget and w26 those run. Blocks are entered
//! and left through `trampoline` and go straight from one to the next.

use super::a64::*;
use super::shared::*;
use std::mem::offset_of;

const CPU: Reg = 19;
const RAM: Reg = 20;
const STATE: Reg = 21;
const FPU: Reg = 22;
/// Holds an indirect branch's target over its condition.
const TARGET: Reg = 23;
const LAG: Reg = 24;
const BUDGET: Reg = 25;
/// The budget when the blocks were entered: what has gone from it is the instructions run.
const ENTRY_BUDGET: Reg = 26;
const RAM_LIMIT: Reg = 27;

/// Floating-point result registers (D4 for lane 0, D5 for lane 1).
const RESULT: Reg = 4;

/// Host registers holding cached guest GPRs within a block.
const CACHED_REGS: [Reg; 13] = [4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 28];

#[derive(Clone, Copy, Default)]
struct RegMap {
    mapping: [Option<Reg>; 32],
    cached: [(u32, Reg, bool); 13],
    count: usize,
}

impl RegMap {
    fn new(words: &[u32]) -> Self {
        let mut reads = [0u32; 32];
        let mut writes = [0u32; 32];
        for &word in words {
            record_gpr_usage(word, &mut reads, &mut writes);
        }
        let mut candidates: Vec<(u32, u32)> = (0..32)
            .map(|g| (g, reads[g as usize] + writes[g as usize]))
            .filter(|&(_, uses)| uses > 0)
            .collect();
        candidates.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let count = candidates.len().min(CACHED_REGS.len());
        let mut mapping = [None; 32];
        let mut cached = [(0, 0, false); 13];

        for (i, &(guest, _)) in candidates[..count].iter().enumerate() {
            let host = CACHED_REGS[i];
            let is_written = writes[guest as usize] > 0;
            mapping[guest as usize] = Some(host);
            cached[i] = (guest, host, is_written);
        }

        Self { mapping, cached, count }
    }

    fn load_all(&self, e: &mut Emitter) {
        for &(guest, host, _) in &self.cached[..self.count] {
            e.ldr(W, host, CPU, gpr(guest));
        }
    }

    fn flush_dirty(&self, e: &mut Emitter) {
        for &(guest, host, is_written) in &self.cached[..self.count] {
            if is_written {
                e.str(W, host, CPU, gpr(guest));
            }
        }
    }

    fn read(&self, e: &mut Emitter, g: u32, scratch: Reg) -> Reg {
        if let Some(host) = self.mapping[g as usize] {
            host
        } else {
            e.ldr(W, scratch, CPU, gpr(g));
            scratch
        }
    }

    fn dst(&self, g: u32, scratch: Reg) -> Reg {
        if let Some(host) = self.mapping[g as usize] {
            host
        } else {
            scratch
        }
    }

    fn write_back(&self, e: &mut Emitter, g: u32, val: Reg) {
        if self.mapping[g as usize].is_none() {
            e.str(W, val, CPU, gpr(g));
        }
    }
}

/// The entry and exit every run goes through, at `base`: `enter(cpu, ram, fpu, state)` sets
/// up the registers and jumps to the state's target; `leave` (the second result, an address)
/// writes the counters back and returns.
#[allow(dead_code)]
pub fn trampoline(base: usize) -> (Vec<u32>, usize) {
    let mut e = Emitter::default();
    e.stp(FP, LR, SP, -96, true);
    e.mov(X, FP, SP);
    e.stp(19, 20, SP, 16, false);
    e.stp(21, 22, SP, 32, false);
    e.stp(23, 24, SP, 48, false);
    e.stp(25, 26, SP, 64, false);
    e.stp(27, 28, SP, 80, false);

    e.mov(X, CPU, R0);
    e.mov(X, RAM, R1);
    e.mov(X, FPU, R2);
    e.mov(X, STATE, R3);
    e.ldr(W, LAG, STATE, offset_of!(State, lag) as i32);
    e.ldr(W, BUDGET, STATE, offset_of!(State, budget) as i32);
    e.mov(W, ENTRY_BUDGET, BUDGET);
    e.mov_imm(W, RAM_LIMIT, (RAM_SIZE - 4) as u64);
    e.ldr(X, 16, STATE, offset_of!(State, target) as i32);
    e.br(16);

    let leave = base + 4 * e.here();
    e.str(W, LAG, STATE, offset_of!(State, lag) as i32);
    e.str(W, BUDGET, STATE, offset_of!(State, budget) as i32);
    e.alu(Op::Sub, W, ENTRY_BUDGET, ENTRY_BUDGET, BUDGET);
    e.str(W, ENTRY_BUDGET, STATE, offset_of!(State, ran) as i32);
    e.ldp(27, 28, SP, 80, false);
    e.ldp(25, 26, SP, 64, false);
    e.ldp(23, 24, SP, 48, false);
    e.ldp(21, 22, SP, 32, false);
    e.ldp(19, 20, SP, 16, false);
    e.ldp(FP, LR, SP, 96, true);
    e.ret();
    (e.code, leave)
}

/// The time base as stepping reads it: with the clocks of the catch-ups the blocks made themselves
/// (`State::pending`), counted as `Cpu::tick` counts them. Uses R1 and R2.
fn read_time_base(e: &mut Emitter, dst: Reg, upper: bool) {
    e.ldr(W, R1, STATE, offset_of!(State64, pending) as i32);
    e.ldrb(R2, CPU, CPU_TIME_BASE_PHASE);
    e.alu(Op::Add, W, R1, R1, R2);
    e.mov_imm(W, R2, 12);
    e.udiv(W, R1, R1, R2);
    e.ldr(X, R2, CPU, CPU_TIME_BASE);
    e.alu(Op::Add, X, R2, R2, R1);
    if upper {
        e.lsr(X, dst, R2, 32);
    } else {
        e.mov(W, dst, R2);
    }
}

/// Takes one of the catch-ups the blocks may make themselves (`State::ticks_left`), if any are left: the
/// branch it returns is taken when none are.
fn count_a_tick(e: &mut Emitter) -> usize {
    e.ldr(W, R0, STATE, offset_of!(State64, ticks_left) as i32);
    let none_left = e.cbz(false, W, R0);
    e.add_signed(W, R0, R0, -1, R1);
    e.str(W, R0, STATE, offset_of!(State64, ticks_left) as i32);
    none_left
}

/// Back to the host through the trampoline's `leave`.
fn leave(e: &mut Emitter) {
    e.ldr(X, 16, STATE, offset_of!(State, leave) as i32);
    e.br(16);
}

/// Whether a branch at `from` reaches `to` (both addresses).
#[allow(dead_code)]
pub fn reaches(from: usize, to: usize) -> bool {
    let offset = to as i64 - from as i64;
    // Safety: from is an address of published code.
    let word = unsafe { (from as *const u32).read() };
    if word & 0x7c00_0000 == 0x1400_0000 {
        (-(1 << 27)..1 << 27).contains(&offset)
    } else {
        (-(1 << 20)..1 << 20).contains(&offset)
    }
}

/// The word to point at `to` for the slot at `slot` (both addresses): the slot's branch, or for a
/// compare-and-branch that cannot reach it the branch that starts its stub. None when neither reaches.
pub fn link_site(slot: usize, to: usize) -> Option<usize> {
    if reaches(slot, to) {
        return Some(slot);
    }
    // Safety: a slot is a word of published code.
    let word = unsafe { (slot as *const u32).read() };
    if word & 0x7c00_0000 == 0x1400_0000 {
        return None;
    }
    let stub = slot.wrapping_add_signed(((word << 8) as i32 >> 13) as isize * 4);
    reaches(stub, to).then_some(stub)
}

/// A branch from the next word to `target` (an address).
fn branch_to(e: &mut Emitter, layout: Layout, target: usize) {
    let from = layout.at + 4 * e.here();
    let offset = (target as i64 - from as i64) >> 2;
    e.emit(patched(0x1400_0000, offset));
}

/// The branch `word` at `slot` (an address) pointed at `target`.
#[allow(dead_code)]
pub fn retarget(word: u32, slot: usize, target: usize) -> u32 {
    let offset = (target as i64 - slot as i64) >> 2;
    patched(word, offset)
}

/// The block at guest address `pc` (in the fixed RAM mapping) whose words are `words` (as many as
/// could be read), for `layout`, or None when its first instruction has no translation.
pub fn compile(pc: u32, words: &[u32], layout: Layout) -> Option<Compiled> {
    let count = words.iter().take(MAX_INSTRUCTIONS).position(|&word| !translated(word) || ends(word));
    let count = match count {
        Some(at) if translated(words[at]) => at + 1,
        Some(at) => at,
        None => words.len().min(MAX_INSTRUCTIONS),
    };
    if count == 0 {
        return None;
    }
    let words = &words[..count];
    let reg_map = RegMap::new(words);
    let mut clocks = vec![0];
    for (index, &instruction) in words.iter().enumerate() {
        clocks.push(clocks[index] + crate::clocks(instruction));
    }
    let total = clocks[count];
    let any_floating = words.iter().any(|&word| floating(word));
    // An operation's FR, FI and FPRF cannot be seen when a later one in the block replaces them with
    // nothing reading the FPSCR between (a block left between them is the exception, at a load or
    // store outside RAM, and only `mffs` would tell); XX, which it would also set, is checked on entry.
    let mut flags_dead = vec![false; count];
    if layout.sticky_inexact {
        let mut live = true;
        for (index, &word) in words.iter().enumerate().rev() {
            match float_operation(word) {
                Some(FloatOperation::Arithmetic { .. }) => {
                    flags_dead[index] = !live;
                    live = false;
                }
                Some(FloatOperation::Compare { .. }) => live = true,
                Some(_) => {}
                None if floating(word) && float_access(word).is_none() => live = true,
                None => {}
            }
        }
    }
    let any_dead = flags_dead.contains(&true);
    // Only an instruction left to the helper can change the rounding mode: without one in the block,
    // the mode is checked once on entry, not at each operation.
    let any_arithmetic = words.iter().any(|&word| matches!(float_operation(word), Some(FloatOperation::Arithmetic { .. })));
    let rounding_stable = !words.iter().any(|&word| floating(word) && float_access(word).is_none() && float_operation(word).is_none());
    let mut e = Emitter::default();
    let (mut not_entered, mut stale, mut resume_not_entered, mut resume_stale) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut exits = Vec::new();
    let mut clean_exits = Vec::new();
    let mut stubs = Vec::new();
    let mut fpscr_calls = Vec::new();

    #[derive(Clone, Copy)]
    enum ExpectedLit {
        Double(u64),
        Single(u32),
    }

    let mut expected_literals = Vec::new();
    let mut chunks = words.chunks_exact(2);
    for pair in chunks.by_ref() {
        let mut bytes = [0u8; 8];
        bytes[..4].copy_from_slice(&pair[0].to_be_bytes());
        bytes[4..].copy_from_slice(&pair[1].to_be_bytes());
        expected_literals.push(ExpectedLit::Double(u64::from_le_bytes(bytes)));
    }
    for &word in chunks.remainder() {
        expected_literals.push(ExpectedLit::Single(word.swap_bytes()));
    }
    let mut literal_fixes: Vec<(usize, usize)> = Vec::new();

    let msr_check = |e: &mut Emitter, not_entered: &mut Vec<usize>| {
        if any_floating {
            e.ldr(W, R0, CPU, CPU_MSR);
            e.tst_imm(W, R0, MSR_FP as u64);
            not_entered.push(e.b(Cond::Eq));
        }
        if any_dead || (any_arithmetic && rounding_stable) {
            e.ldr(W, R0, FPU, FPSCR);
            if any_arithmetic && rounding_stable {
                e.tst_imm(W, R0, 3);
                not_entered.push(e.b(Cond::Ne));
            }
            if any_dead {
                e.tst_imm(W, R0, XX as u64);
                not_entered.push(e.b(Cond::Eq));
            }
        }
    };
    let source_check = |e: &mut Emitter, stale: &mut Vec<usize>, fixes: &mut Vec<(usize, usize)>| {
        e.mov_imm(X, R3, (pc & 0x01ff_ffff) as u64);
        e.alu(Op::Add, X, R3, RAM, R3);
        if expected_literals.len() == 1 {
            let fix = e.here();
            match expected_literals[0] {
                ExpectedLit::Double(_) => {
                    e.ldr_literal(X, R1, 0);
                    fixes.push((fix, 0));
                    e.ldr(X, R2, R3, 0);
                    e.cmp(X, R2, R1);
                }
                ExpectedLit::Single(_) => {
                    e.ldr_literal(W, R1, 0);
                    fixes.push((fix, 0));
                    e.ldr(W, R2, R3, 0);
                    e.cmp(W, R2, R1);
                }
            }
            stale.push(e.b(Cond::Ne));
            return;
        }
        let mut byte_offset = 0i32;
        let mut first = true;
        for (lit_idx, lit) in expected_literals.iter().enumerate() {
            match *lit {
                ExpectedLit::Double(_) => {
                    let fix = e.here();
                    e.ldr_literal(X, R1, 0);
                    fixes.push((fix, lit_idx));
                    if first {
                        e.ldr(X, R2, R3, byte_offset);
                        e.alu(Op::Eor, X, R2, R2, R1);
                        first = false;
                    } else {
                        e.ldr(X, R0, R3, byte_offset);
                        e.alu(Op::Eor, X, R0, R0, R1);
                        e.alu(Op::Orr, X, R2, R2, R0);
                    }
                    byte_offset += 8;
                }
                ExpectedLit::Single(_) => {
                    let fix = e.here();
                    e.ldr_literal(W, R1, 0);
                    fixes.push((fix, lit_idx));
                    if first {
                        e.ldr(W, R2, R3, byte_offset);
                        e.alu(Op::Eor, W, R2, R2, R1);
                        first = false;
                    } else {
                        e.ldr(W, R0, R3, byte_offset);
                        e.alu(Op::Eor, W, R0, R0, R1);
                        e.alu(Op::Orr, X, R2, R2, R0);
                    }
                    byte_offset += 4;
                }
            }
        }
        e.cmp_imm(X, R2, 0);
        stale.push(e.b(Cond::Ne));
    };

    e.cmp_imm(W, BUDGET, count as u64);
    not_entered.push(e.b(Cond::Lo));
    msr_check(&mut e, &mut not_entered);
    // The source is compared with RAM only when the instruction cache has been invalidated since
    // the last time (see `Cpu::code_epoch`).
    e.ldr(W, R0, CPU, CPU_CODE_EPOCH);
    let epoch_load = e.here();
    e.ldr_literal(W, R1, 0);
    e.cmp(W, R0, R1);
    let source_may_differ = e.b(Cond::Ne);
    let body_begins = e.here();
    reg_map.load_all(&mut e);

    let mut bodies = Vec::new();
    let mut end = End::Next;
    for (index, &instruction) in words.iter().enumerate() {
        bodies.push(e.here() as u32);
        let address = pc.wrapping_add(4 * index as u32);
        end = if let Some(access) = float_access(instruction) {
            float_memory(&mut e, &reg_map, layout, address, instruction, access, index, &mut exits, &mut clean_exits, &mut stubs);
            End::Next
        } else if let Some(operation) = float_operation(instruction) {
            float_code(&mut e, &reg_map, instruction, operation, layout.helper, index, &mut clean_exits, &mut fpscr_calls, flags_dead[index], rounding_stable);
            End::Next
        } else if floating(instruction) {
            call_helper(&mut e, &reg_map, layout.helper, instruction, index, &mut clean_exits);
            End::Next
        } else {
            instruction_code(&mut e, &reg_map, address, instruction, index, &mut exits, &mut stubs)
        };
    }

    reg_map.flush_dirty(&mut e);

    e.add_signed(W, LAG, LAG, total as i64, R0);
    e.add_signed(W, BUDGET, BUDGET, -(count as i64), R0);

    // The devices catch up at a branch once the slice's clocks have passed.
    let ends_slice = match end {
        End::Next => None,
        End::InterruptsOn { .. } => Some(e.cbz(true, W, R2)),
        _ => {
            e.cmp_imm(W, LAG, crate::SLICE as u64);
            Some(e.b(Cond::Ge))
        }
    };
    let after_slice_check = e.here();

    let mut slots = Vec::new();
    match end {
        End::Next => slots.push((e.b(Cond::Al), pc.wrapping_add(4 * count as u32))),
        End::Static(target) | End::InterruptsOn { fall: target } => slots.push((e.b(Cond::Al), target)),
        End::Conditional { taken, fall } if taken == pc && idle_loop(words) => {
            slots.push((e.cbz(false, W, R2), fall));
            e.mov_imm(W, R0, (crate::SLICE - 1) as u64);
            e.alu(Op::Sub, W, R0, R0, LAG);
            e.mov_imm(W, R1, total as u64);
            e.udiv(W, R0, R0, R1);
            e.mov_imm(W, R1, 3);
            e.udiv(W, R1, BUDGET, R1);
            e.cmp(W, R0, R1);
            e.csel(W, R0, R0, R1, Cond::Lo);
            e.mov_imm(W, R1, total as u64);
            e.mul(W, R1, R0, R1);
            e.alu(Op::Add, W, LAG, LAG, R1);
            e.mov_imm(W, R1, 3);
            e.mul(W, R1, R0, R1);
            e.alu(Op::Sub, W, BUDGET, BUDGET, R1);
            branch_to(&mut e, layout, layout.at);
        }
        End::Conditional { taken, fall } => {
            slots.push((e.cbz(true, W, R2), taken));
            slots.push((e.b(Cond::Al), fall));
        }
        End::Indirect { fall } => {
            slots.push((e.cbz(false, W, R2), fall));

            // Fast path: lookup TARGET in block_cache.
            // Check TARGET range: 0x8000_0000..0x8180_0000.
            // (TARGET ^ 0x8000_0000) maps 0x8000_0000..0x8180_0000 to 0..0x0180_0000.
            e.imm(Op::Eor, W, R0, TARGET, 0x8000_0000, R1);
            e.cmp(W, R0, RAM_LIMIT);
            let not_in_ram = e.b(Cond::Hi);

            // Load block_cache pointer (null when verify mode is active).
            e.ldr(X, R1, STATE, offset_of!(State64, block_cache) as i32);
            let no_cache = e.cbz(false, X, R1);

            // Extract slot index (bits 2..15 of physical address, i.e. 14 bits -> 0..16383).
            e.ubfx(X, R2, R0, 2, 14);
            // Each entry is 16 bytes: entry_addr = block_cache + (slot << 4).
            e.alu_shifted(Op::Add, X, R1, R1, R2, Shift::Lsl(4));

            // Check physical address tag matches TARGET.
            e.ldr(W, R2, R1, 0);
            e.cmp(W, R2, R0);
            let entry_mismatch = e.b(Cond::Ne);

            // Check code pointer is non-null.
            e.ldr(X, 16, R1, 8);
            let null_code = e.cbz(false, X, 16);

            // Cache hit: branch directly to the compiled target block.
            e.br(16);

            // Cache miss or fallback: leave to Rust dispatcher.
            e.patch_here(not_in_ram);
            e.patch_here(no_cache);
            e.patch_here(entry_mismatch);
            e.patch_here(null_code);
            e.str(W, TARGET, CPU, CPU_PC);
            e.mov_imm(X, R1, 0);
            e.str(X, R1, STATE, offset_of!(State64, slot) as i32);
            e.mov_imm(W, R0, NEXT as u64);
            leave(&mut e);
        }
    }

    if let Some(ends_slice) = ends_slice {
        e.patch_here(ends_slice);
        // A catch-up the devices have nothing to do at: the clocks are owed to them and the block goes on.
        e.cmp_imm(W, LAG, crate::QUIET_TICK as u64);
        let too_many = e.b(Cond::Hi);
        let ticks_spent = count_a_tick(&mut e);
        e.ldr(W, R0, STATE, offset_of!(State64, pending) as i32);
        e.alu(Op::Add, W, R0, R0, LAG);
        e.str(W, R0, STATE, offset_of!(State64, pending) as i32);
        e.mov_imm(W, LAG, 0);
        let back = e.b(Cond::Al);
        e.patch(back, after_slice_check);
        e.patch_here(ticks_spent);
        e.patch_here(too_many);
        match end {
            End::Next => unreachable!("no catch-up without a branch"),
            End::Static(target) | End::InterruptsOn { fall: target } => e.mov_imm(W, R0, target as u64),
            End::Conditional { taken, fall } => {
                e.mov_imm(W, R0, fall as u64);
                e.mov_imm(W, R1, taken as u64);
                e.cmp_imm(W, R2, 0);
                e.csel(W, R0, R1, R0, Cond::Ne);
            }
            End::Indirect { fall } => {
                e.mov_imm(W, R0, fall as u64);
                e.cmp_imm(W, R2, 0);
                e.csel(W, R0, TARGET, R0, Cond::Ne);
            }
        }
        e.str(W, R0, CPU, CPU_PC);
        e.mov_imm(W, R0, CAUGHT_UP_BOUNDARY as u64);
        leave(&mut e);
    }

    for (slot, target) in slots {
        // A compare-and-branch reaches 1 MB: for a block further away its stub starts with a branch that
        // reaches further, here to the next word.
        let compare_and_branch = e.code[slot] & 0x7c00_0000 != 0x1400_0000;
        e.patch_here(slot);
        if compare_and_branch {
            e.emit(0x1400_0001);
        }
        e.mov_imm(W, R0, target as u64);
        e.str(W, R0, CPU, CPU_PC);
        e.mov_imm(X, R1, (layout.at + 4 * slot) as u64);
        e.str(X, R1, STATE, offset_of!(State, slot) as i32);
        e.mov_imm(W, R0, NEXT as u64);
        leave(&mut e);
    }

    // The source is as it was translated, for this epoch too.
    e.patch_here(source_may_differ);
    source_check(&mut e, &mut stale, &mut literal_fixes);
    e.ldr(W, R0, CPU, CPU_CODE_EPOCH);
    let epoch_address = e.here();
    e.adr_later(R1);
    e.str(W, R0, R1, 0);
    let source_same = e.b(Cond::Al);
    e.patch(source_same, body_begins);

    // Entered in the middle, at the state's `resume`: after the block's own code, which runs far more often.
    let resume = e.here() as u32;
    e.ldr(W, R0, STATE, offset_of!(State, skipped) as i32);
    e.alu(Op::Add, W, R2, BUDGET, R0);
    e.cmp_imm(W, R2, count as u64);
    resume_not_entered.push(e.b(Cond::Lo));
    msr_check(&mut e, &mut resume_not_entered);
    source_check(&mut e, &mut resume_stale, &mut literal_fixes);
    e.ldr(W, R0, STATE, offset_of!(State, skipped) as i32);
    e.ldr(W, R1, STATE, offset_of!(State, skipped_clocks) as i32);
    e.alu(Op::Add, W, BUDGET, BUDGET, R0);
    e.alu(Op::Sub, W, LAG, LAG, R1);
    reg_map.load_all(&mut e);
    e.ldr(X, 16, STATE, offset_of!(State, resume) as i32);
    e.br(16);

    for (branches, reason, at_start) in
        [(not_entered, NOT_ENTERED, true), (stale, STALE, true), (resume_not_entered, NOT_ENTERED, false), (resume_stale, STALE, false)]
    {
        if branches.is_empty() {
            continue;
        }
        for branch in branches {
            e.patch_here(branch);
        }
        if at_start {
            e.mov_imm(W, R0, pc as u64);
            e.str(W, R0, CPU, CPU_PC);
        }
        e.mov_imm(W, R0, reason as u64);
        leave(&mut e);
    }

    for stub in stubs {
        outside_ram(&mut e, &reg_map, layout, stub, &mut exits, &mut clean_exits);
    }

    let mut leaves = Vec::new();
    let mut clean_leaves = Vec::new();
    for (branch, index) in exits {
        e.patch_here(branch);
        e.mov_imm(W, R0, index as u64);
        e.mov_imm(W, R3, LEFT as u64);
        leaves.push(e.b(Cond::Al));
    }
    for (branch, index) in clean_exits {
        e.patch_here(branch);
        e.mov_imm(W, R0, index as u64);
        e.mov_imm(W, R3, LEFT as u64);
        clean_leaves.push(e.b(Cond::Al));
    }
    if !leaves.is_empty() || !clean_leaves.is_empty() {
        if !leaves.is_empty() {
            for branch in leaves {
                e.patch_here(branch);
            }
            reg_map.flush_dirty(&mut e);
        }
        for branch in clean_leaves {
            e.patch_here(branch);
        }
        e.mov_imm(W, R1, pc as u64);
        e.alu_shifted(Op::Add, W, R1, R1, R0, Shift::Lsl(2));
        e.str(W, R1, CPU, CPU_PC);
        let table_branch = e.b(Cond::Al);
        let table = e.here();
        for &value in &clocks {
            e.emit(value);
        }
        e.patch_here(table_branch);
        let offset = table as i32 - e.here() as i32;
        e.adr(R2, offset);
        e.ldr_scaled(R2, R2, R0);
        e.alu(Op::Add, W, LAG, LAG, R2);
        e.alu(Op::Sub, W, BUDGET, BUDGET, R0);
        e.mov(W, R0, R3);
        leave(&mut e);
    }

        if !fpscr_calls.is_empty() {
        let stub_at = e.here();
        for call in fpscr_calls {
            e.patch(call, stub_at);
        }
        emit_fpscr_stub(&mut e);
    }

    if !expected_literals.is_empty() {
        let mut literal_offsets = Vec::with_capacity(expected_literals.len());
        for lit in &expected_literals {
            let pos = e.here();
            literal_offsets.push(pos);
            match *lit {
                ExpectedLit::Double(val) => {
                    e.emit((val & 0xffff_ffff) as u32);
                    e.emit((val >> 32) as u32);
                }
                ExpectedLit::Single(val) => {
                    e.emit(val);
                }
            }
        }
        for (fix_at, lit_idx) in literal_fixes {
            let lit_at = literal_offsets[lit_idx];
            let offset_bytes = ((lit_at as isize - fix_at as isize) * 4) as i32;
            e.patch_ldr_literal(fix_at, offset_bytes);
        }
    }
    let epoch_at = e.here();
    e.emit(layout.code_epoch);
    e.patch_ldr_literal(epoch_load, ((epoch_at - epoch_load) * 4) as i32);
    e.patch_adr(epoch_address, ((epoch_at - epoch_address) * 4) as i32);

    Some(Compiled { code: e.code, instructions: count, clocks, bodies, resume, flags_dead: any_dead })
}

/// Sets CR field `field` from the flags of a compare just made (signed or not), with XER's SO.
fn compare_field(e: &mut Emitter, field: u32, signed: bool) {
    let lt_cond = if signed { Cond::Lt } else { Cond::Lo };
    let gt_cond = if signed { Cond::Gt } else { Cond::Hi };
    e.cset(W, R2, lt_cond);
    e.lsl(W, R2, R2, 3);
    e.cset(W, R1, gt_cond);
    e.alu_shifted(Op::Orr, W, R2, R2, R1, Shift::Lsl(2));
    e.cset(W, R1, Cond::Eq);
    e.alu_shifted(Op::Orr, W, R2, R2, R1, Shift::Lsl(1));
    e.ldr(W, R3, CPU, CPU_XER);
    e.alu_shifted(Op::Orr, W, R2, R2, R3, Shift::Lsr(31));
    let shift = 28 - 4 * field;
    e.ldr(W, R3, CPU, CPU_CR);
    e.bfi(W, R3, R2, shift, 4);
    e.str(W, R3, CPU, CPU_CR);
}

fn record(e: &mut Emitter, value: Reg) {
    e.cmp_imm(W, value, 0);
    compare_field(e, 0, true);
}

fn store_carry(e: &mut Emitter) {
    e.cset(W, R1, Cond::Hs);
    e.ldr(W, R3, CPU, CPU_XER);
    e.bfi(W, R3, R1, 29, 1);
    e.str(W, R3, CPU, CPU_XER);
}

fn load_carry(e: &mut Emitter) {
    e.ldr(W, R3, CPU, CPU_XER);
    e.tst_imm(W, R3, XER_CA as u64);
    e.csetm(W, R1, Cond::Ne);
    e.alu(Op::Adds, W, ZR, R1, R1);
}

fn branch_condition(e: &mut Emitter, bo: u32, bi: u32, decrement: bool) {
    if decrement && bo & 4 == 0 {
        e.mov_imm(W, R2, 1);
        e.ldr(W, R0, CPU, CPU_CTR);
        e.alu_imm(Op::Subs, W, R0, R0, 1);
        e.str(W, R0, CPU, CPU_CTR);
        e.csel(W, R2, R2, ZR, if bo & 2 != 0 { Cond::Eq } else { Cond::Ne });
        if bo & 16 == 0 {
            e.ldr(W, R0, CPU, CPU_CR);
            e.tst_imm(W, R0, (0x8000_0000u32 >> bi) as u64);
            e.csel(W, R2, R2, ZR, if bo & 8 != 0 { Cond::Ne } else { Cond::Eq });
        }
    } else if bo & 16 == 0 {
        e.ldr(W, R0, CPU, CPU_CR);
        e.tst_imm(W, R0, (0x8000_0000u32 >> bi) as u64);
        e.cset(W, R2, if bo & 8 != 0 { Cond::Ne } else { Cond::Eq });
    } else {
        e.mov_imm(W, R2, 1);
    }
}

fn link(e: &mut Emitter, address: u32, instruction: u32) {
    if instruction & 1 != 0 {
        e.mov_imm(W, R0, address.wrapping_add(4) as u64);
        e.str(W, R0, CPU, CPU_LR);
    }
}

fn checked_address(e: &mut Emitter, reg_map: &RegMap, a: u32, offset: Offset, size: u32, index: usize, exits: &mut Vec<(usize, usize)>) {
    match offset {
        Offset::Register(b) => {
            let src_b = reg_map.read(e, b, R0);
            if a != 0 {
                let src_a = reg_map.read(e, a, R1);
                e.alu(Op::Add, W, R0, src_a, src_b);
            } else if src_b != R0 {
                e.mov(W, R0, src_b);
            }
        }
        Offset::Constant(value) if a == 0 => e.mov_imm(W, R0, value as u64),
        Offset::Constant(value) => {
            let simm = value as i16 as i64;
            let src_a = reg_map.read(e, a, R0);
            if simm == 0 {
                if src_a != R0 {
                    e.mov(W, R0, src_a);
                }
            } else {
                e.add_signed(W, R0, src_a, simm, R1);
            }
        }
    }
    assert!(e.alu_imm(Op::Eor, W, R1, R0, 0x8000_0000));
    if size == 4 {
        e.cmp(W, R1, RAM_LIMIT);
    } else {
        let limit = RAM_SIZE.saturating_sub(size as u32);
        e.mov_imm(W, R2, limit as u64);
        e.cmp(W, R1, R2);
    }
    exits.push((e.b(Cond::Hi), index));
}

fn memory_access(e: &mut Emitter, reg_map: &RegMap, address: u32, instruction: u32, access: Access, index: usize, stubs: &mut Vec<OutsideRam>) {
    let (d, a) = ((instruction >> 21) & 31, (instruction >> 16) & 31);
    let mut outside = Vec::new();
    let offset = if access.indexed {
        Offset::Register((instruction >> 11) & 31)
    } else {
        Offset::Constant(instruction as i16 as i32 as u32)
    };
    checked_address(e, reg_map, a, offset, access.size, index, &mut outside);
    if access.load {
        let dst_d = reg_map.dst(d, R2);
        match access.size {
            4 => {
                e.ldr_uxtw(W, dst_d, RAM, R1);
                if !access.reversed {
                    e.rev(W, dst_d, dst_d);
                }
            }
            1 => e.ldrb_uxtw(dst_d, RAM, R1),
            _ => {
                e.ldrh_uxtw(dst_d, RAM, R1);
                if !access.reversed {
                    e.rev16(dst_d, dst_d);
                }
                if access.signed {
                    e.sxth(W, dst_d, dst_d);
                }
            }
        }
        reg_map.write_back(e, d, dst_d);
    } else {
        let src_d = reg_map.read(e, d, R2);
        match access.size {
            4 => {
                let to_store = if !access.reversed {
                    e.rev(W, R2, src_d);
                    R2
                } else {
                    src_d
                };
                e.str_uxtw(W, to_store, RAM, R1);
            }
            1 => e.strb_uxtw(src_d, RAM, R1),
            _ => {
                let to_store = if !access.reversed {
                    e.rev16(R2, src_d);
                    R2
                } else {
                    src_d
                };
                e.strh_uxtw(to_store, RAM, R1);
            }
        }
    }
    if access.update {
        if let Some(host_a) = reg_map.mapping[a as usize] {
            e.mov(W, host_a, R0);
        } else {
            e.str(W, R0, CPU, gpr(a));
        }
    }
    let reachable = if access.load { (DEVICES, DEVICES_SIZE) } else { (FIFO, FIFO_SIZE) };
    let plain_store = !access.load && !access.update && !access.reversed;
    let gather = plain_store.then_some(GatherStore::Integer { size: access.size as u32 });
    stubs.push(OutsideRam { outside, instruction, address, index, reachable, gather, back: e.here() });
}

/// Where a load or store found its address (w0) outside RAM: one within what it may reach, or in the
/// fake virtual memory, runs in the interpreter's code (`Layout::interpret`, which refuses while blocks are verified); any other leaves
/// before the instruction. A store to the pipe that leaves it unfilled runs here.
fn outside_ram(e: &mut Emitter, reg_map: &RegMap, layout: Layout, stub: OutsideRam, exits: &mut Vec<(usize, usize)>, clean_exits: &mut Vec<(usize, usize)>) {
    let OutsideRam { outside, instruction, address, index, reachable, gather, back } = stub;
    let mut branches = outside.into_iter().map(|(branch, _)| branch);
    if let Some(branch) = branches.next() {
        e.patch_here(branch);
    }
    let across: Vec<usize> = branches.collect();
    if layout.fast_devices && access(instruction).is_some_and(|a| a.load && a.size == 2 && !a.update && !a.signed && !a.reversed) {
        e.mov_imm(W, R1, u64::from(CP_STATUS));
        e.cmp(W, R0, R1);
        let other = e.b(Cond::Ne);
        let d = (instruction >> 21) & 31;
        let dst = reg_map.dst(d, R2);
        e.ldr(W, dst, STATE, offset_of!(State, cp_status) as i32);
        reg_map.write_back(e, d, dst);
        let done = e.b(Cond::Al);
        e.patch(done, back);
        e.patch_here(other);
    }
    e.mov_imm(W, R1, reachable.0 as u64);
    e.alu(Op::Sub, W, R1, R0, R1);
    e.mov_imm(W, R2, reachable.1 as u64);
    e.cmp(W, R1, R2);
    let within = if let Some(store) = gather.filter(|_| layout.fast_devices) {
        let not_pipe = e.b(Cond::Hs);
        let fills = gather_store(e, reg_map, store, instruction);
        let done = e.b(Cond::Al);
        e.patch(done, back);
        e.patch_here(not_pipe);
        fills
    } else {
        e.b(Cond::Lo)
    };
    e.mov_imm(W, R1, FAKE_VMEM as u64);
    e.alu(Op::Sub, W, R1, R0, R1);
    e.mov_imm(W, R2, FAKE_VMEM_SIZE as u64);
    e.cmp(W, R1, R2);
    exits.push((e.b(Cond::Hs), index));
    e.patch_here(within);
    reg_map.flush_dirty(e);
    e.ldr(X, R0, STATE, offset_of!(State, machine) as i32);
    e.mov_imm(W, R1, instruction as u64);
    e.mov_imm(W, R2, address as u64);
    e.mov_imm(X, 16, layout.interpret as u64);
    e.blr(16);
    e.cmp_imm(W, R0, 0);
    clean_exits.push((e.b(Cond::Ne), index));
    reg_map.load_all(e);
    let done = e.b(Cond::Al);
    e.patch(done, back);
    for branch in across {
        exits.push((branch, index));
    }
}

/// A store found to be to the write-gather pipe: its bytes go after those gathered. The branch
/// returned, taken with nothing changed, is for a store that would fill the pipe, which sends a burst.
fn gather_store(e: &mut Emitter, reg_map: &RegMap, store: GatherStore, instruction: u32) -> usize {
    const MACHINE: Reg = 17;
    const BYTES: Reg = 16;
    let d = (instruction >> 21) & 31;
    let size = store.size();
    e.ldr(X, MACHINE, STATE, offset_of!(State, machine) as i32);
    e.mov_imm(W, R1, u64::from(GATHER_COUNT));
    e.ldrb_uxtw(R1, MACHINE, R1);
    e.cmp_imm(W, R1, u64::from(32 - size));
    let fills = e.b(Cond::Hs);
    e.mov_imm(W, BYTES, u64::from(GATHER_BYTES));
    e.alu(Op::Add, X, BYTES, MACHINE, BYTES);
    match store {
        GatherStore::Integer { size } => {
            let value = reg_map.read(e, d, R2);
            match size {
                4 => {
                    e.rev(W, R2, value);
                    e.str_uxtw(W, R2, BYTES, R1);
                }
                2 => {
                    e.rev16(R2, value);
                    e.strh_uxtw(R2, BYTES, R1);
                }
                _ => e.strb_uxtw(value, BYTES, R1),
            }
        }
        GatherStore::Single => store_single(e, d, BYTES),
        GatherStore::Quantized { one, integer: None } => store_quantized_floats(e, d, one, BYTES),
        GatherStore::Quantized { one, integer: Some((format, scale)) } => quantized_integer(e, d, one, false, format, scale, BYTES),
    }
    e.alu_imm(Op::Add, W, R1, R1, u64::from(size));
    e.mov_imm(W, R2, u64::from(GATHER_COUNT));
    e.strb_uxtw(R1, MACHINE, R2);
    fills
}

/// Stores an FPR's double as a single at `base` + w1 (w2 and d0 change).
fn store_single(e: &mut Emitter, d: u32, base: Reg) {
    e.fldr_double(0, FPU, fpr(d, 0, false));
    e.fcvt_to_single(0, 0);
    e.fmov_from_single(R2, 0);
    e.rev(W, R2, R2);
    e.str_uxtw(W, R2, base, R1);
}

/// psq_st's floating-point format at `base` + w1, a denormal becoming a zero of its sign (w2, w3 and d0 change).
fn store_quantized_floats(e: &mut Emitter, d: u32, one: bool, base: Reg) {
    for lane in 0..if one { 1 } else { 2 } {
        e.fldr_double(0, FPU, fpr(d, lane, false));
        e.fcvt_to_single(0, 0);
        e.fmov_from_single(R2, 0);
        e.ubfx(W, R3, R2, 23, 8);
        e.cmp_imm(W, R3, 0);
        assert!(e.alu_imm(Op::And, W, R3, R2, 0x8000_0000));
        e.csel(W, R2, R3, R2, Cond::Eq);
        e.rev(W, R2, R2);
        e.alu_imm(Op::Add, W, R3, R1, 4 * lane as u64);
        e.str_uxtw(W, R2, base, R3);
    }
}

fn call_helper(e: &mut Emitter, reg_map: &RegMap, helper: usize, instruction: u32, index: usize, clean_exits: &mut Vec<(usize, usize)>) {
    reg_map.flush_dirty(e);
    e.ldr(X, R0, STATE, offset_of!(State, machine) as i32);
    e.mov_imm(W, R1, instruction as u64);
    e.mov_imm(X, 16, helper as u64);
    e.blr(16);
    e.cmp_imm(W, R0, 0);
    clean_exits.push((e.b(Cond::Ne), index));
    reg_map.load_all(e);
}

fn widen(e: &mut Emitter) {
    e.ubfx(W, R0, R2, 23, 8);
    e.cmp_imm(W, R0, 0);
    let denormal = e.b(Cond::Eq);

    e.alu_imm(Op::Add, W, 16, R0, 896);
    e.mov_imm(W, 17, 2047);
    e.cmp_imm(W, R0, 255);
    e.csel(W, 16, 17, 16, Cond::Eq);

    e.ubfx(X, R0, R2, 0, 23);
    e.lsl(X, 16, 16, 52);
    e.alu_shifted(Op::Orr, X, 16, 16, R0, Shift::Lsl(29));
    e.lsr(W, R0, R2, 31);
    e.alu_shifted(Op::Orr, X, R2, 16, R0, Shift::Lsl(63));
    let done = e.b(Cond::Al);

    e.patch_here(denormal);
    e.fmov_to_single(0, R2);
    e.fcvt_to_double(0, 0);
    e.fmov_from_double(R2, 0);
    e.patch_here(done);
}

fn float_memory(
    e: &mut Emitter,
    reg_map: &RegMap,
    layout: Layout,
    address: u32,
    instruction: u32,
    (kind, load, update, offset): (Float, bool, bool, Offset),
    index: usize,
    exits: &mut Vec<(usize, usize)>,
    clean_exits: &mut Vec<(usize, usize)>,
    stubs: &mut Vec<OutsideRam>,
) {
    let helper = layout.helper;
    let (d, a) = ((instruction >> 21) & 31, (instruction >> 16) & 31);
    let mut other_format = None;
    // The integer format and scale a quantized load or store is translated for.
    let mut integer = None;
    if let Float::Quantized { gqr: n, .. } = kind {
        let value = layout.gqrs[n as usize];
        let (format, scale_bits, mask) = if load {
            ((value >> 16) & 7, (value >> 24) & 63, 7 << 16 | 63 << 24)
        } else {
            (value & 7, (value >> 8) & 63, 7 | 63 << 8)
        };
        e.ldr(W, R2, CPU, gqr(n));
        if matches!(format, 4..=7) {
            e.imm(Op::And, W, R3, R2, u64::from(mask), R1);
            e.mov_imm(W, R1, u64::from(value & mask));
            e.cmp(W, R3, R1);
            other_format = Some(e.b(Cond::Ne));
            integer = Some((format, ((scale_bits as i32) << 26) >> 26));
        } else {
            e.mov_imm(W, R3, if load { 7 << 16 } else { 7 });
            e.tst(W, R2, R3);
            other_format = Some(e.b(Cond::Ne));
        }
    }
    let size = match (kind, integer) {
        (Float::Quantized { one, .. }, Some((format, _))) => (if matches!(format, 4 | 6) { 1 } else { 2 }) * (if one { 1 } else { 2 }),
        (Float::Double, _) => 8,
        (Float::Quantized { one: false, .. }, _) => 8,
        _ => 4,
    };
    let mut outside = Vec::new();
    checked_address(e, reg_map, a, offset, size, index, if load { exits } else { &mut outside });
    if update {
        if let Some(host_a) = reg_map.mapping[a as usize] {
            e.mov(W, host_a, R0);
        } else {
            e.str(W, R0, CPU, gpr(a));
        }
    }
    if let (Float::Quantized { one, .. }, Some((format, scale))) = (kind, integer) {
        quantized_integer(e, d, one, load, format, scale, RAM);
    } else { match (kind, load) {
        (Float::Single, true) => {
            e.ldr_uxtw(W, R2, RAM, R1);
            e.rev(W, R2, R2);
            widen(e);
            e.str(X, R2, FPU, fpr(d, 0, false));
            e.str(X, R2, FPU, fpr(d, 1, false));
        }
        (Float::Double, true) => {
            e.ldr_uxtw(X, R2, RAM, R1);
            e.rev(X, R2, R2);
            e.str(X, R2, FPU, fpr(d, 0, false));
        }
        (Float::Quantized { one, .. }, true) => {
            for lane in 0..if one { 1 } else { 2 } {
                e.alu_imm(Op::Add, W, R3, R1, 4 * lane as u64);
                e.ldr_uxtw(W, R2, RAM, R3);
                e.rev(W, R2, R2);
                widen(e);
                e.str(X, R2, FPU, fpr(d, lane, false));
            }
            if one {
                e.mov_imm(X, R0, 0x3ff0_0000_0000_0000);
                e.str(X, R0, FPU, fpr(d, 1, false));
            }
        }
        (Float::Single, false) => store_single(e, d, RAM),
        (Float::Double, false) => {
            e.ldr(X, R2, FPU, fpr(d, 0, false));
            e.rev(X, R2, R2);
            e.str_uxtw(X, R2, RAM, R1);
        }
        (Float::Word, _) => {
            e.ldr(W, R2, FPU, fpr(d, 0, false));
            e.rev(W, R2, R2);
            e.str_uxtw(W, R2, RAM, R1);
        }
        (Float::Quantized { one, .. }, false) => store_quantized_floats(e, d, one, RAM),
    } }
    if !outside.is_empty() {
        let gather = match kind {
            _ if update => None,
            Float::Single => Some(GatherStore::Single),
            Float::Quantized { one, .. } => Some(GatherStore::Quantized { one, integer }),
            _ => None,
        };
        stubs.push(OutsideRam { outside, instruction, address, index, reachable: (FIFO, FIFO_SIZE), gather, back: e.here() });
    }
    if let Some(branch) = other_format {
        let done = e.b(Cond::Al);
        e.patch_here(branch);
        call_helper(e, reg_map, helper, instruction, index, clean_exits);
        e.patch_here(done);
    }
}

/// A quantized load or store in an integer format (its offset from `base` in w1): as `Fpu::quantized_memory`
/// does, the integer scaled by a power of two (exact in a double, and in a single for 16 bits at
/// these scales), the value going out truncated and clamped, a NaN as the format's largest.
fn quantized_integer(e: &mut Emitter, d: u32, one: bool, load: bool, format: u32, scale: i32, base: Reg) {
    let count = if one { 1 } else { 2 };
    let size: u32 = if matches!(format, 4 | 6) { 1 } else { 2 };
    let signed = format >= 6;
    let factor = 2f64.powi(if load { -scale } else { scale });
    if scale != 0 {
        e.mov_imm(X, R0, factor.to_bits());
        e.fmov_to_double(3, R0);
    }
    if load {
        for lane in 0..count {
            e.alu_imm(Op::Add, W, R3, R1, u64::from(size * lane));
            if size == 1 {
                e.ldrb_uxtw(R2, RAM, R3);
                if signed {
                    e.sxtb(W, R2, R2);
                }
            } else {
                e.ldrh_uxtw(R2, RAM, R3);
                e.rev16(R2, R2);
                if signed {
                    e.sxth(W, R2, R2);
                }
            }
            e.int_to_double(signed, 0, R2);
            if scale != 0 {
                e.fp_double(Fp::Mul, 0, 0, 3);
            }
            e.fstr_double(0, FPU, fpr(d, lane, false));
        }
        if one {
            e.mov_imm(X, R0, 0x3ff0_0000_0000_0000);
            e.str(X, R0, FPU, fpr(d, 1, false));
        }
        return;
    }
    let (min, max): (i32, i32) = match format {
        4 => (0, 255),
        5 => (0, 65535),
        6 => (-128, 127),
        _ => (-32768, 32767),
    };
    for lane in 0..count {
        e.fldr_double(0, FPU, fpr(d, lane, false));
        if scale != 0 {
            e.fp_double(Fp::Mul, 0, 0, 3);
        }
        e.double_to_int(R2, 0);
        e.mov_imm(W, R3, max as u64);
        e.cmp(W, R2, R3);
        e.csel(W, R2, R3, R2, Cond::Gt);
        e.fcmp_double(0, 0);
        e.csel(W, R2, R3, R2, Cond::Vs);
        e.mov_imm(W, R3, u64::from(min as u32));
        e.cmp(W, R2, R3);
        e.csel(W, R2, R3, R2, Cond::Lt);
        e.alu_imm(Op::Add, W, R0, R1, u64::from(size * lane));
        if size == 1 {
            e.strb_uxtw(R2, base, R0);
        } else {
            e.rev16(R2, R2);
            e.strh_uxtw(R2, base, R0);
        }
    }
}

fn float_code(e: &mut Emitter, reg_map: &RegMap, instruction: u32, operation: FloatOperation, helper: usize, index: usize, clean_exits: &mut Vec<(usize, usize)>, fpscr_calls: &mut Vec<usize>, flags_dead: bool, rounding_checked: bool) {
    let (d, a, b, c) = ((instruction >> 21) & 31, (instruction >> 16) & 31, (instruction >> 11) & 31, (instruction >> 6) & 31);
    let mut slow = Vec::new();
    match operation {
        FloatOperation::Sign { paired, xo } => {
            for lane in 0..if paired { 2 } else { 1 } {
                e.ldr(X, R0, FPU, fpr(b, lane, false));
                match xo {
                    40 => { e.alu_imm(Op::Eor, X, R0, R0, 1 << 63); }
                    136 => { e.alu_imm(Op::Orr, X, R0, R0, 1 << 63); }
                    264 => { e.alu_imm(Op::And, X, R0, R0, !(1 << 63)); }
                    _ => {}
                }
                e.str(X, R0, FPU, fpr(d, lane, false));
            }
        }
        FloatOperation::Merge { a_lane, b_lane } => {
            e.fldr_double(1, FPU, fpr(a, a_lane, false));
            e.fldr_double(2, FPU, fpr(b, b_lane, false));
            e.fstr_double(1, FPU, fpr(d, 0, false));
            e.fstr_double(2, FPU, fpr(d, 1, false));
        }
        FloatOperation::Compare { lane } => {
            e.fldr_double(1, FPU, fpr(a, lane, false));
            e.fldr_double(2, FPU, fpr(b, lane, false));
            e.fcmp_double(1, 2);
            slow.push(e.b(Cond::Vs));
            e.cset(W, R0, Cond::Mi);
            e.lsl(W, R0, R0, 3);
            e.cset(W, R1, Cond::Gt);
            e.alu_shifted(Op::Orr, W, R0, R0, R1, Shift::Lsl(2));
            e.cset(W, R1, Cond::Eq);
            e.alu_shifted(Op::Orr, W, R0, R0, R1, Shift::Lsl(1));
            let shift = 28 - 4 * (d >> 2);
            e.ldr(W, R1, CPU, CPU_CR);
            e.bfi(W, R1, R0, shift, 4);
            e.str(W, R1, CPU, CPU_CR);
            e.ldr(W, R1, FPU, FPSCR);
            e.bfi(W, R1, R0, 12, 4);
            e.str(W, R1, FPU, FPSCR);
        }
        FloatOperation::Select { paired } => {
            for lane in 0..if paired { 2 } else { 1 } {
                e.fldr_double(1, FPU, fpr(a, lane, false));
                e.fcmp_double_zero(1);
                e.fldr_double(2, FPU, fpr(c, lane, false));
                e.fldr_double(3, FPU, fpr(b, lane, false));
                e.fcsel_double(1, 2, 3, Cond::Ge);
                e.fstr_double(1, FPU, fpr(d, lane, false));
            }
        }
        FloatOperation::Arithmetic { kind, operation } => {
            arithmetic(e, kind, operation, (a, b, c), flags_dead, rounding_checked, &mut slow);
            if !flags_dead {
                let class = if (kind, operation) == (Precision::Paired, 11) { RESULT + 1 } else { RESULT };
                e.fmov_from_double(R0, class);
                fpscr_calls.push(e.bl());
            }
            match kind {
                Precision::Double => e.fstr_double(RESULT, FPU, fpr(d, 0, false)),
                Precision::Single => {
                    e.fstr_double(RESULT, FPU, fpr(d, 0, false));
                    e.fstr_double(RESULT, FPU, fpr(d, 1, false));
                }
                Precision::Paired => {
                    e.fstr_double(RESULT, FPU, fpr(d, 0, false));
                    e.fstr_double(RESULT + 1, FPU, fpr(d, 1, false));
                }
            }
        }
    }
    if !slow.is_empty() {
        let done = e.b(Cond::Al);
        for branch in slow {
            e.patch_here(branch);
        }
        call_helper(e, reg_map, helper, instruction, index, clean_exits);
        e.patch_here(done);
    }
}

fn emit_fpscr_stub(e: &mut Emitter) {
    e.lsl(X, R1, R0, 1);
    e.cmp_imm(X, R1, 0);
    e.mov_imm(W, R1, 0x4000);
    e.mov_imm(W, R3, 0x2000);
    e.csel(W, R1, R1, R3, Cond::Ne);
    e.tst_imm(X, R0, 1 << 63);
    e.mov_imm(W, R3, 0x10000);
    e.csel(W, R3, R3, WZR, Cond::Ne);
    e.alu(Op::Add, W, R0, R1, R3);
    e.cmp_imm(W, R0, 0x14000);
    e.mov_imm(W, R1, 0x8000);
    e.csel(W, R0, R1, R0, Cond::Eq);
    e.ldr(W, R3, FPU, FPSCR);
    e.alu_imm(Op::Bic, W, R3, R3, (FI | FR | 0x1f000) as u64);
    e.alu(Op::Orr, W, R3, R3, R2);
    e.alu(Op::Orr, W, R3, R3, R0);
    e.tst_imm(W, R2, FI as u64);
    let exact = e.b(Cond::Eq);
    e.tst_imm(W, R3, XX as u64);
    e.mov_imm(W, R1, FX as u64);
    e.csel(W, R1, WZR, R1, Cond::Eq);
    e.alu(Op::Orr, W, R3, R3, R1);
    e.alu_imm(Op::Orr, W, R3, R3, XX as u64);
    e.alu_imm(Op::Bic, W, R3, R3, (VX | FEX) as u64);
    e.mov_imm(W, R0, INVALID as u64);
    e.tst(W, R3, R0);
    e.mov_imm(W, R1, VX as u64);
    e.csel(W, R1, R1, WZR, Cond::Ne);
    e.alu(Op::Orr, W, R3, R3, R1);
    e.alu_shifted(Op::And, W, R0, R3, R3, Shift::Lsr(22));
    e.tst_imm(W, R0, 0xf8);
    e.mov_imm(W, R1, FEX as u64);
    e.csel(W, R1, R1, WZR, Cond::Ne);
    e.alu(Op::Orr, W, R3, R3, R1);
    e.patch_here(exact);
    e.str(W, R3, FPU, FPSCR);
    e.ret();
}

fn arithmetic(e: &mut Emitter, kind: Precision, operation: u32, (a, b, c): (u32, u32, u32), flags_dead: bool, rounding_checked: bool, slow: &mut Vec<usize>) {
    if !rounding_checked {
        e.ldr(W, R0, FPU, FPSCR);
        e.tst_imm(W, R0, 3);
        slow.push(e.b(Cond::Ne));
    }
    if !flags_dead {
        e.mov_imm(W, R2, 0);
    }

    let input = |e: &mut Emitter, reg: Reg, n: u32, lane: u32, slow: &mut Vec<usize>| {
        e.ldr(X, R0, FPU, fpr(n, lane, false));
        e.ubfx(X, R1, R0, 52, 11);
        e.cmp_imm(X, R1, 0x7ff);
        slow.push(e.b(Cond::Eq));
        e.fmov_to_double(reg, R0);
    };

    let lanes: Vec<(u32, u32, u32, u32, u32)> = match (kind, operation) {
        (Precision::Paired, 10) => vec![(21, 0, 1, 0, RESULT)],
        (Precision::Paired, 11) => vec![(21, 0, 1, 0, RESULT + 1)],
        (Precision::Paired, 12) => vec![(25, 0, 0, 0, RESULT), (25, 1, 1, 0, RESULT + 1)],
        (Precision::Paired, 13) => vec![(25, 0, 0, 1, RESULT), (25, 1, 1, 1, RESULT + 1)],
        (Precision::Paired, 14) => vec![(29, 0, 0, 0, RESULT), (29, 1, 1, 0, RESULT + 1)],
        (Precision::Paired, 15) => vec![(29, 0, 0, 1, RESULT), (29, 1, 1, 1, RESULT + 1)],
        (Precision::Paired, _) => vec![(operation, 0, 0, 0, RESULT), (operation, 1, 1, 1, RESULT + 1)],
        _ => vec![(operation, 0, 0, 0, RESULT)],
    };

    for (calc, a_lane, b_lane, c_lane, result) in lanes {
        let uses_b = calc != 25;
        let uses_c = matches!(calc, 25 | 28..=31);
        input(e, 1, a, a_lane, slow);
        if uses_b {
            input(e, 2, b, b_lane, slow);
        }
        if uses_c {
            input(e, 3, c, c_lane, slow);
        }
        match calc {
            18 => {
                e.fmov_from_double(R1, 2);
                e.alu_imm(Op::And, X, R1, R1, !(1 << 63));
                e.cmp_imm(X, R1, 0);
                slow.push(e.b(Cond::Eq));
                e.fp_double(Fp::Div, 0, 1, 2);
            }
            20 => e.fp_double(Fp::Sub, 0, 1, 2),
            21 => e.fp_double(Fp::Add, 0, 1, 2),
            25 => e.fp_double(Fp::Mul, 0, 1, 3),
            28 => e.fnmsub_double(0, 1, 3, 2),
            29 => e.fmadd_double(0, 1, 3, 2),
            30 => {
                e.fnmsub_double(0, 1, 3, 2);
                e.fneg_double(0, 0);
            }
            31 => {
                e.fmadd_double(0, 1, 3, 2);
                e.fneg_double(0, 0);
            }
            _ => unreachable!(),
        }
        e.fmov_double(result, 0);
        e.fcmp_double_zero(0);
        let zero = e.b(Cond::Eq);
        if kind == Precision::Double {
            e.fmov_from_double(R0, 0);
            e.ubfx(X, R0, R0, 52, 11);
            e.cmp_imm(X, R0, 0);
            slow.push(e.b(Cond::Eq));
            e.cmp_imm(X, R0, 0x7ff);
            slow.push(e.b(Cond::Eq));
            e.patch_here(zero);
            continue;
        }
        e.fcvt_to_single(6, 0);
        e.fmov_from_single(R0, 6);
        e.ubfx(W, R0, R0, 23, 8);
        e.cmp_imm(W, R0, 0);
        slow.push(e.b(Cond::Eq));
        e.cmp_imm(W, R0, 255);
        slow.push(e.b(Cond::Eq));
        e.fcvt_to_double(result, 6);
        if !flags_dead {
            e.fcmp_double(result, 0);
            e.cset(W, R1, Cond::Ne);
            e.alu_shifted(Op::Orr, W, R2, R2, R1, Shift::Lsl(17));
            e.fabs_double(6, result);
            e.fabs_double(7, 0);
            e.fcmp_double(6, 7);
            e.cset(W, R1, Cond::Gt);
            e.alu_shifted(Op::Orr, W, R2, R2, R1, Shift::Lsl(18));
        }
        e.patch_here(zero);
    }
    match (kind, operation) {
        (Precision::Paired, 10) => e.fldr_double(RESULT + 1, FPU, fpr(c, 1, false)),
        (Precision::Paired, 11) => e.fldr_double(RESULT, FPU, fpr(c, 0, false)),
        _ => {}
    }
}

fn instruction_code(e: &mut Emitter, reg_map: &RegMap, address: u32, instruction: u32, index: usize, exits: &mut Vec<(usize, usize)>, stubs: &mut Vec<OutsideRam>) -> End {
    let op = instruction >> 26;
    let d = (instruction >> 21) & 31;
    let a = (instruction >> 16) & 31;
    let b = (instruction >> 11) & 31;
    let simm = instruction as i16 as i32 as u32;
    let uimm = instruction & 0xffff;
    let rc = instruction & 1 != 0;
    if let Some(access) = access(instruction) {
        memory_access(e, reg_map, address, instruction, access, index, stubs);
        return End::Next;
    }
    match op {
        8 => {
            let src_a = reg_map.read(e, a, R0);
            let dst_d = reg_map.dst(d, R0);
            e.mov_imm(W, R1, simm as u64);
            e.alu(Op::Subs, W, dst_d, R1, src_a);
            store_carry(e);
            reg_map.write_back(e, d, dst_d);
        }
        12 | 13 => {
            let src_a = reg_map.read(e, a, R0);
            let dst_d = reg_map.dst(d, R0);
            e.mov_imm(W, R1, simm as u64);
            e.alu(Op::Adds, W, dst_d, src_a, R1);
            store_carry(e);
            reg_map.write_back(e, d, dst_d);
            if op == 13 {
                record(e, dst_d);
            }
        }
        7 => {
            let src_a = reg_map.read(e, a, R0);
            let dst_d = reg_map.dst(d, R0);
            e.mov_imm(W, R1, simm as u64);
            e.mul(W, dst_d, src_a, R1);
            reg_map.write_back(e, d, dst_d);
        }
        10 | 11 => {
            let src_a = reg_map.read(e, a, R0);
            let right = if op == 10 { uimm } else { simm };
            if !e.alu_imm(Op::Subs, W, ZR, src_a, right as u64) {
                e.mov_imm(W, R1, right as u64);
                e.cmp(W, src_a, R1);
            }
            compare_field(e, d >> 2, op == 11);
        }
        14 | 15 => {
            let value = if op == 15 { simm << 16 } else { simm };
            let dst_d = reg_map.dst(d, R0);
            if a == 0 {
                e.mov_imm(W, dst_d, value as u64);
            } else {
                let src_a = reg_map.read(e, a, R0);
                e.add_signed(W, dst_d, src_a, value as i32 as i64, R1);
            }
            reg_map.write_back(e, d, dst_d);
        }
        16 => {
            branch_condition(e, d, a, true);
            link(e, address, instruction);
            let taken = if instruction & 2 != 0 { simm & !3 } else { address.wrapping_add(simm & !3) };
            return End::Conditional { taken, fall: address.wrapping_add(4) };
        }
        18 => {
            let displacement = (((instruction & 0x03ff_fffc) as i32) << 6 >> 6) as u32;
            let target = if instruction & 2 != 0 { displacement } else { address.wrapping_add(displacement) };
            link(e, address, instruction);
            return End::Static(target);
        }
        19 if xo(instruction) == 0 => {
            let (to, from) = (d >> 2, a >> 2);
            e.ldr(W, R0, CPU, CPU_CR);
            e.lsr(W, R1, R0, 28 - 4 * from);
            e.bfi(W, R0, R1, 28 - 4 * to, 4);
            e.str(W, R0, CPU, CPU_CR);
        }
        19 if xo(instruction) == 150 => {}
        19 if xo(instruction) != 16 && xo(instruction) != 528 => {
            let x = xo(instruction);
            e.ldr(W, R0, CPU, CPU_CR);
            e.lsr(W, R1, R0, 31 - a);
            e.lsr(W, R2, R0, 31 - b);
            if x == 417 {
                e.alu_imm(Op::Eor, W, R2, R2, 1);
            }
            let operation = match x {
                33 | 417 | 449 => Op::Orr,
                129 => Op::Bic,
                193 | 289 => Op::Eor,
                _ => Op::And,
            };
            e.alu(operation, W, R1, R1, R2);
            if matches!(x, 33 | 225 | 289) {
                e.alu_imm(Op::Eor, W, R1, R1, 1);
            }
            e.bfi(W, R0, R1, 31 - d, 1);
            e.str(W, R0, CPU, CPU_CR);
        }
        46 | 47 => {
            let size = 4 * (32 - d);
            let simm = instruction as i16 as i32 as u32;
            if a == 0 {
                e.mov_imm(W, R0, simm as u64);
            } else {
                let src_a = reg_map.read(e, a, R0);
                e.add_signed(W, R0, src_a, simm as i16 as i64, R1);
            }
            e.tst_imm(W, R0, 3);
            exits.push((e.b(Cond::Ne), index));
            assert!(e.alu_imm(Op::Eor, W, R1, R0, 0x8000_0000));
            e.mov_imm(W, R2, (RAM_SIZE - size) as u64);
            e.cmp(W, R1, R2);
            exits.push((e.b(Cond::Hi), index));
            for (slot, register) in (d..32).enumerate() {
                e.alu_imm(Op::Add, W, R3, R1, 4 * slot as u64);
                if op == 46 {
                    let dst_reg = reg_map.dst(register, R2);
                    e.ldr_uxtw(W, dst_reg, RAM, R3);
                    e.rev(W, dst_reg, dst_reg);
                    reg_map.write_back(e, register, dst_reg);
                } else {
                    let src_reg = reg_map.read(e, register, R2);
                    e.rev(W, R2, src_reg);
                    e.str_uxtw(W, R2, RAM, R3);
                }
            }
        }
        19 => {
            let to_ctr = xo(instruction) == 528;
            e.ldr(W, TARGET, CPU, if to_ctr { CPU_CTR } else { CPU_LR });
            e.alu_imm(Op::Bic, W, TARGET, TARGET, 3);
            branch_condition(e, d, a, !to_ctr);
            link(e, address, instruction);
            return End::Indirect { fall: address.wrapping_add(4) };
        }
        21 => {
            let mb = (instruction >> 6) & 31;
            let me = (instruction >> 1) & 31;
            let src_d = reg_map.read(e, d, R0);
            let dst_a = reg_map.dst(a, R0);
            if b != 0 && mb == 0 && me == 31 - b {
                e.lsl(W, dst_a, src_d, b);
            } else if b != 0 && me == 31 && mb == 32 - b {
                e.lsr(W, dst_a, src_d, 32 - b);
            } else if b == 0 {
                let mask = crate::cpu::rotate_mask(mb, me);
                e.imm(Op::And, W, dst_a, src_d, mask as u64, R1);
            } else {
                let mask = crate::cpu::rotate_mask(mb, me);
                e.ror(W, dst_a, src_d, (32 - b) % 32);
                e.imm(Op::And, W, dst_a, dst_a, mask as u64, R1);
            }
            reg_map.write_back(e, a, dst_a);
            if rc {
                record(e, dst_a);
            }
        }
        20 | 23 => {
            let mask = crate::cpu::rotate_mask((instruction >> 6) & 31, (instruction >> 1) & 31);
            let src_d = reg_map.read(e, d, R0);
            if src_d != R0 {
                e.mov(W, R0, src_d);
            }
            if op == 23 {
                let src_b = reg_map.read(e, b, R1);
                if src_b != R1 {
                    e.mov(W, R1, src_b);
                }
                e.alu_imm(Op::And, W, R1, R1, 31);
                e.alu(Op::Sub, W, R1, ZR, R1);
                e.rorv(W, R0, R0, R1);
            } else if b != 0 {
                e.ror(W, R0, R0, (32 - b) % 32);
            }
            e.imm(Op::And, W, R0, R0, mask as u64, R1);
            if op == 20 {
                let src_a = reg_map.read(e, a, R2);
                e.imm(Op::Bic, W, R2, src_a, mask as u64, R1);
                e.alu(Op::Orr, W, R0, R0, R2);
            }
            if let Some(host_a) = reg_map.mapping[a as usize] {
                e.mov(W, host_a, R0);
            } else {
                e.str(W, R0, CPU, gpr(a));
            }
            if rc {
                record(e, R0);
            }
        }
        24..=29 => {
            let value = if op & 1 != 0 { uimm << 16 } else { uimm };
            let src_d = reg_map.read(e, d, R0);
            let dst_a = reg_map.dst(a, R0);
            let operation = match op {
                24 | 25 => Op::Orr,
                26 | 27 => Op::Eor,
                _ => Op::And,
            };
            e.imm(operation, W, dst_a, src_d, value as u64, R1);
            reg_map.write_back(e, a, dst_a);
            if op >= 28 {
                record(e, dst_a);
            }
        }
        31 => match xo(instruction) {
            x @ (0 | 32) => {
                let src_a = reg_map.read(e, a, R0);
                let src_b = reg_map.read(e, b, R1);
                e.cmp(W, src_a, src_b);
                compare_field(e, d >> 2, x == 0);
            }
            x @ (8 | 10 | 136 | 138 | 200 | 202 | 232 | 234) => {
                if matches!(x, 136 | 138 | 200 | 202 | 232 | 234) {
                    load_carry(e);
                }
                let src_a = reg_map.read(e, a, R0);
                if src_a != R0 {
                    e.mov(W, R0, src_a);
                }
                if matches!(x, 8 | 10 | 136 | 138) {
                    let src_b = reg_map.read(e, b, R1);
                    if src_b != R1 {
                        e.mov(W, R1, src_b);
                    }
                }
                if matches!(x, 232 | 234) {
                    e.mov_imm(W, R1, u32::MAX as u64);
                }
                if matches!(x, 200 | 232) {
                    e.alu(Op::Orn, W, R0, ZR, R0);
                }
                let dst_d = reg_map.dst(d, R0);
                match x {
                    8 => e.alu(Op::Subs, W, dst_d, R1, R0),
                    10 => e.alu(Op::Adds, W, dst_d, R0, R1),
                    136 => e.sbcs(dst_d, R1, R0),
                    200 | 202 => e.adcs(dst_d, R0, ZR),
                    _ => e.adcs(dst_d, R0, R1),
                }
                store_carry(e);
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            x @ (459 | 491) => {
                let src_a = reg_map.read(e, a, R0);
                let src_b = reg_map.read(e, b, R1);
                if x == 491 {
                    e.sdiv(W, R2, src_a, src_b);
                    e.cmn(W, src_b, 1);
                    e.cset(W, R3, Cond::Eq);
                    e.mov_imm(W, IP0, 0x8000_0000);
                    e.cmp(W, src_a, IP0);
                    e.csel(W, R3, R3, WZR, Cond::Eq);
                    e.cmp_imm(W, R3, 0);
                    e.csel(W, R2, WZR, R2, Cond::Ne);
                } else {
                    e.udiv(W, R2, src_a, src_b);
                }
                e.cmp_imm(W, src_b, 0);
                let dst_d = reg_map.dst(d, R2);
                e.csel(W, dst_d, WZR, R2, Cond::Eq);
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            x @ (11 | 75) => {
                let src_a = reg_map.read(e, a, R0);
                let src_b = reg_map.read(e, b, R1);
                e.mull(x == 75, R2, src_a, src_b);
                let dst_d = reg_map.dst(d, R3);
                e.lsr(X, dst_d, R2, 32);
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            19 => {
                let dst_d = reg_map.dst(d, R0);
                e.ldr(W, dst_d, CPU, CPU_CR);
                reg_map.write_back(e, d, dst_d);
            }
            144 => {
                let fields = (instruction >> 12) & 255;
                let mask = (0..8).filter(|field| fields & (0x80 >> field) != 0).fold(0u32, |mask, field| mask | 15 << (28 - 4 * field));
                let src_d = reg_map.read(e, d, R1);
                if src_d != R1 {
                    e.mov(W, R1, src_d);
                }
                e.ldr(W, R0, CPU, CPU_CR);
                e.imm(Op::Bic, W, R0, R0, mask as u64, R2);
                e.imm(Op::And, W, R1, R1, mask as u64, R2);
                e.alu(Op::Orr, W, R0, R0, R1);
                e.str(W, R0, CPU, CPU_CR);
            }
            54 | 86 | 246 | 278 | 470 | 598 | 854 => {}
            x @ (266 | 40 | 235 | 104) => {
                let src_a = reg_map.read(e, a, R0);
                let dst_d = reg_map.dst(d, R0);
                match x {
                    266 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Add, W, dst_d, src_a, src_b);
                    }
                    40 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Sub, W, dst_d, src_b, src_a);
                    }
                    235 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.mul(W, dst_d, src_a, src_b);
                    }
                    _ => {
                        e.alu(Op::Sub, W, dst_d, ZR, src_a);
                    }
                }
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            x @ (28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 | 922 | 954 | 26) => {
                let src_d = reg_map.read(e, d, R0);
                let dst_a = reg_map.dst(a, R0);
                match x {
                    444 if d == b => {
                        if dst_a != src_d {
                            e.mov(W, dst_a, src_d);
                        }
                    }
                    444 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Orr, W, dst_a, src_d, src_b);
                    }
                    28 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::And, W, dst_a, src_d, src_b);
                    }
                    60 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Bic, W, dst_a, src_d, src_b);
                    }
                    316 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Eor, W, dst_a, src_d, src_b);
                    }
                    412 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Orn, W, dst_a, src_d, src_b);
                    }
                    124 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Orr, W, dst_a, src_d, src_b);
                        e.alu(Op::Orn, W, dst_a, ZR, dst_a);
                    }
                    476 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::And, W, dst_a, src_d, src_b);
                        e.alu(Op::Orn, W, dst_a, ZR, dst_a);
                    }
                    284 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Eor, W, dst_a, src_d, src_b);
                        e.alu(Op::Orn, W, dst_a, ZR, dst_a);
                    }
                    922 => e.sxth(W, dst_a, src_d),
                    954 => e.sxtb(W, dst_a, src_d),
                    _ => e.clz(W, dst_a, src_d),
                }
                reg_map.write_back(e, a, dst_a);
                if rc {
                    record(e, dst_a);
                }
            }
            824 => {
                let src_d = reg_map.read(e, d, R0);
                let dst_a = reg_map.dst(a, R0);
                e.ldr(W, R3, CPU, CPU_XER);
                e.alu_imm(Op::Bic, W, R3, R3, XER_CA as u64);
                if b != 0 {
                    e.tst_imm(W, src_d, (1u64 << b) - 1);
                    e.cset(W, R2, Cond::Ne);
                    e.cmp_imm(W, src_d, 0);
                    e.csel(W, R2, WZR, R2, Cond::Ge);
                    e.alu_shifted(Op::Orr, W, R3, R3, R2, Shift::Lsl(29));
                    e.asr(W, dst_a, src_d, b);
                } else if dst_a != src_d {
                    e.mov(W, dst_a, src_d);
                }
                e.str(W, R3, CPU, CPU_XER);
                reg_map.write_back(e, a, dst_a);
                if rc {
                    record(e, dst_a);
                }
            }
            x @ (24 | 536 | 792) => {
                let src_d = reg_map.read(e, d, R0);
                let src_b = reg_map.read(e, b, R1);
                let dst_a = reg_map.dst(a, R0);
                if x == 792 {
                    e.alu_imm(Op::And, W, R1, src_b, 63);
                    e.asrv(W, R2, src_d, R1);
                    e.lslv(W, R3, R2, R1);
                    e.cmp(W, R3, src_d);
                    e.cset(W, R1, Cond::Ne);
                    e.cmp_imm(W, src_d, 0);
                    e.csel(W, R1, WZR, R1, Cond::Ge);
                    e.ldr(W, R3, CPU, CPU_XER);
                    e.alu_imm(Op::Bic, W, R3, R3, XER_CA as u64);
                    e.alu_shifted(Op::Orr, W, R3, R3, R1, Shift::Lsl(29));
                    e.str(W, R3, CPU, CPU_XER);
                    if dst_a != R2 {
                        e.mov(W, dst_a, R2);
                    }
                } else {
                    e.alu_imm(Op::And, W, R1, src_b, 63);
                    e.cmp_imm(W, R1, 32);
                    e.csel(W, R2, WZR, src_d, Cond::Ge);
                    if x == 24 {
                        e.lslv(W, dst_a, R2, R1);
                    } else {
                        e.lsrv(W, dst_a, R2, R1);
                    }
                }
                reg_map.write_back(e, a, dst_a);
                if rc {
                    record(e, dst_a);
                }
            }
            83 => {
                let dst_d = reg_map.dst(d, R0);
                e.ldr(W, dst_d, CPU, CPU_MSR);
                reg_map.write_back(e, d, dst_d);
            }
            // mtmsr: only the interrupt enable may change here. r2 for the block's end: it was clear and now is set.
            146 => {
                let value = reg_map.read(e, d, R0);
                e.ldr(W, R1, CPU, CPU_MSR);
                e.alu(Op::Eor, W, R2, R1, value);
                e.tst_imm(W, R2, u64::from(!crate::cpu::MSR_EE));
                exits.push((e.b(Cond::Ne), index));
                e.str(W, value, CPU, CPU_MSR);
                e.alu(Op::And, W, R2, R2, value);
                return End::InterruptsOn { fall: address.wrapping_add(4) };
            }
            339 => {
                let spr = spr(instruction);
                let dst_d = reg_map.dst(d, R0);
                if spr == 287 {
                    e.mov_imm(W, dst_d, 0x0008_3214);
                } else if matches!(spr, 268 | 269) {
                    read_time_base(e, dst_d, spr == 269);
                } else if let Some(offset) = mfspr_offset(spr) {
                    e.ldr(W, dst_d, CPU, offset);
                } else {
                    unreachable!("untranslated mfspr");
                }
                reg_map.write_back(e, d, dst_d);
            }
            371 => {
                let dst_d = reg_map.dst(d, R0);
                read_time_base(e, dst_d, spr(instruction) == 269);
                reg_map.write_back(e, d, dst_d);
            }
            467 => {
                let spr = spr(instruction);
                let src_d = reg_map.read(e, d, R0);
                if spr == 1 {
                    e.imm(Op::And, W, R1, src_d, 0xe000_ff7f, R2);
                    e.str(W, R1, CPU, CPU_XER);
                } else if let Some(offset) = mtspr_offset(spr) {
                    e.str(W, src_d, CPU, offset);
                } else {
                    unreachable!("untranslated mtspr");
                }
            }
            _ => unreachable!("an instruction without a translation"),
        },
        _ => unreachable!("an instruction without a translation"),
    }
    End::Next
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAYOUT: Layout = Layout { at: 0x1000_0000, helper: 0x1234, interpret: 0x5678, gqrs: [0; 8], code_epoch: 0, fast_devices: true, sticky_inexact: true };

    #[test]
    fn everything_translated_compiles_a64() {
        let mut compiled = 0;
        for op in 0..64u32 {
            for xo in 0..1024u32 {
                for fields in [0u32, 0x0063_1800, 0x03e0_0000, 0x001f_f800, 0x03ff_f800, 0x0042_0800] {
                    for low in [0, 1] {
                        let word = op << 26 | fields | xo << 1 | low;
                        if translated(word) {
                            assert!(compile(0x8000_0000, &[word, 0x4e80_0020], LAYOUT).is_some(), "{word:#010x}");
                            compiled += 1;
                        }
                    }
                }
            }
        }
        assert!(compiled > 100_000, "{compiled}");
    }

    #[test]
    fn blocks_end_at_branches_and_untranslated_instructions_a64() {
        let addi = 0x3860_0001; // li r3,1
        let b = 0x4800_0008; // b +8
        let sc = 0x4400_0002; // sc
        assert_eq!(compile(0x8000_0000, &[addi, addi, b, addi], LAYOUT).unwrap().instructions, 3);
        assert_eq!(compile(0x8000_0000, &[addi, sc, addi], LAYOUT).unwrap().instructions, 1);
        assert!(compile(0x8000_0000, &[sc, addi], LAYOUT).is_none());
        let block = compile(0x8000_0000, &[addi, addi, b], LAYOUT).unwrap();
        assert_eq!(block.clocks, vec![0, 1, 2, 3]);
    }

    #[test]
    fn reg_map_allocates_most_frequent_registers() {
        // r3 used 4 times, r4 used 2 times, r5 used 1 time
        let addi_r3 = 0x3863_0001; // addi r3, r3, 1 (reads r3, writes r3 -> 2 uses)
        let addi_r4 = 0x3884_0001; // addi r4, r4, 1 (reads r4, writes r4 -> 2 uses)
        let addi_r5 = 0x38a0_0001; // li r5, 1 (writes r5 -> 1 use)
        let words = [addi_r3, addi_r3, addi_r4, addi_r5];
        let map = RegMap::new(&words);
        assert_eq!(map.count, 3);
        assert_eq!(map.mapping[3], Some(CACHED_REGS[0]));
        assert_eq!(map.mapping[4], Some(CACHED_REGS[1]));
        assert_eq!(map.mapping[5], Some(CACHED_REGS[2]));
        assert_eq!(map.mapping[6], None);
        // r3, r4, r5 are all written
        assert!(map.cached[0].2);
        assert!(map.cached[1].2);
        assert!(map.cached[2].2);
    }

    #[test]
    fn reg_map_clean_registers_are_not_flushed() {
        let cmp_r3_r4 = 0x7c03_2000; // cmpw cr0, r3, r4 (reads r3, r4 -> no writes)
        let b = 0x4800_0008; // b +8
        let words = [cmp_r3_r4, b];
        let map = RegMap::new(&words);
        assert_eq!(map.count, 2);
        // Neither r3 nor r4 is written
        assert!(!map.cached[0].2);
        assert!(!map.cached[1].2);
        let mut e = Emitter::default();
        map.flush_dirty(&mut e);
        // Clean registers produce zero flush stores
        assert!(e.code.is_empty());
    }

    #[test]
    fn reg_map_spills_past_thirteen_registers() {
        // Touch 14 distinct registers
        let words = [
            0x3860_0001, // li r3, 1
            0x3880_0002, // li r4, 2
            0x38a0_0003, // li r5, 3
            0x38c0_0004, // li r6, 4
            0x38e0_0005, // li r7, 5
            0x3900_0006, // li r8, 6
            0x3920_0007, // li r9, 7
            0x3940_0008, // li r10, 8
            0x3960_0009, // li r11, 9
            0x3980_000a, // li r12, 10
            0x39a0_000b, // li r13, 11
            0x39c0_000c, // li r14, 12
            0x39e0_000d, // li r15, 13
            0x3a00_000e, // li r16, 14
        ];
        let map = RegMap::new(&words);
        assert_eq!(map.count, 13);
        for g in 3..=15 {
            assert!(map.mapping[g].is_some());
        }
        assert_eq!(map.mapping[16], None);
    }
}
