//! Gekko instructions translated to A32. A block is the instructions from its start up to the
//! first one without a translation (left to the interpreter) or a branch (which ends it), at most
//! `MAX_INSTRUCTIONS`. The code takes the CPU's registers in memory: r4 holds the `Cpu`, r5 the
//! RAM's base, r6 the `State` a run shares with the host, r7 the FPU; r9 counts the slice's
//! clocks (the machine's lag), r10 the instructions left in the budget and r11 those run. Blocks
//! are entered and left through `trampoline` and go straight from one to the next.
//!
//! A block's prologue checks that it runs whole within the budget, that MSR[FP] allows its
//! floating-point instructions, and that RAM still holds the words it was translated from; otherwise it leaves with the PC at its start. A branch to a known
//! address goes through a slot, a branch that first leaves with the PC set and the slot's address
//! in the state, and that the host points at the target's block once there is one. A load or store
//! outside the fixed RAM mapping (0x80000000 + 24 MB) leaves before it: the PC at it, for the
//! interpreter to run (the MMU, the locked cache and faults are the interpreter's), but for integer
//! loads from the device registers and stores to the FIFO port, whose interpreter code the block calls.
//! The floating-point loads and stores of singles and doubles run here (quantized ones while their
//! GQR says float); the other floating-point instructions call back into the interpreter's FPU
//! (`helper`), which reports an access outside RAM or an instruction it refuses the same way.

use super::arm::*;
use super::shared::*;
use std::mem::offset_of;

// A32 has no mtmsr exit. This compiler is also tested on 64-bit hosts,
// where the native backend accepts that instruction.
fn translated(word: u32) -> bool {
    super::shared::translated(word) && !(word >> 26 == 31 && xo(word) == 146)
}

const CPU: Reg = 4;
const RAM: Reg = 5;
const STATE: Reg = 6;
const FPU: Reg = 7;
/// Holds an indirect branch's target over its condition.
const TARGET: Reg = 12;
const LAG: Reg = 9;
const BUDGET: Reg = 10;
const RAN: Reg = 11;
/// What the trampoline saves: r3 (for an eight-byte aligned stack) to r11.
#[allow(dead_code)]
const SAVED: u32 = 0x0ff8;
const R12: Reg = 12;

#[derive(Clone, Copy, Default)]
struct RegMap {
    mapping: [Option<Reg>; 32],
    cached: [(u32, Reg, bool); 2],
    count: usize,
}

impl RegMap {
    fn new(words: &[u32], any_floating: bool) -> Self {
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

        let max_cached = if any_floating { 1 } else { 2 };
        let count = candidates.len().min(max_cached);
        let mut mapping = [None; 32];
        let mut cached = [(0, 0, false); 2];
        let pool: &[Reg] = if any_floating { &[8] } else { &[7, 8] };

        for (i, &(guest, _)) in candidates[..count].iter().enumerate() {
            let host = pool[i];
            let is_written = writes[guest as usize] > 0;
            mapping[guest as usize] = Some(host);
            cached[i] = (guest, host, is_written);
        }

        Self { mapping, cached, count }
    }

    fn load_all(&self, e: &mut Emitter) {
        for &(guest, host, _) in &self.cached[..self.count] {
            e.ldr(host, CPU, gpr(guest));
        }
    }

    fn flush_dirty(&self, e: &mut Emitter) {
        for &(guest, host, is_written) in &self.cached[..self.count] {
            if is_written {
                e.str(host, CPU, gpr(guest));
            }
        }
    }

    fn read(&self, e: &mut Emitter, g: u32, scratch: Reg) -> Reg {
        if let Some(host) = self.mapping[g as usize] {
            host
        } else {
            e.ldr(scratch, CPU, gpr(g));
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
            e.str(val, CPU, gpr(g));
        }
    }
}

/// The entry and exit every run goes through, at `base`: `enter(cpu, ram, fpu, state)` sets
/// up the registers and jumps to the state's target; `leave` (the second result, an address)
/// writes the counters back and returns.
#[allow(dead_code)]
pub(super) fn trampoline(base: usize) -> (Vec<u32>, usize) {
    let mut e = Emitter::default();
    e.push(SAVED | 1 << 14);
    e.mov(CPU, R0);
    e.mov(RAM, R1);
    e.mov(FPU, R2);
    e.mov(STATE, R3);
    e.str(R2, STATE, offset_of!(State, fpu) as i32);
    e.ldr(LAG, STATE, offset_of!(State, lag) as i32);
    e.ldr(BUDGET, STATE, offset_of!(State, budget) as i32);
    imm(&mut e, Cond::Al, Op::Mov, false, RAN, 0, 0);
    e.ldr(12, STATE, offset_of!(State, target) as i32);
    e.bx(12);
    let leave = base + 4 * e.here();
    e.str(LAG, STATE, offset_of!(State, lag) as i32);
    e.str(BUDGET, STATE, offset_of!(State, budget) as i32);
    e.str(RAN, STATE, offset_of!(State, ran) as i32);
    e.pop(SAVED | 1 << 15);
    (e.code, leave)
}

/// The time base as stepping reads it: with the clocks of the catch-ups the blocks made themselves
/// (`State::pending`), counted as `Cpu::tick` counts them. Uses R1, R2 and the flags.
fn read_time_base(e: &mut Emitter, dst: Reg, upper: bool) {
    e.ldr(R1, STATE, offset_of!(State, pending) as i32);
    e.ldrb(R2, CPU, CPU_TIME_BASE_PHASE);
    e.alu(Op::Add, R1, R1, R2);
    imm(e, Cond::Al, Op::Mov, false, R2, 0, 12);
    e.udiv(R1, R1, R2);
    e.ldr(R2, CPU, CPU_TIME_BASE);
    e.alu_shifted(Cond::Al, Op::Add, true, R2, R2, R1, Shift::Lsl(0));
    if upper {
        e.ldr(dst, CPU, CPU_TIME_BASE + 4);
        imm(e, Cond::Al, Op::Adc, false, dst, dst, 0);
    } else {
        e.mov(dst, R2);
    }
}

/// Takes one of the catch-ups the blocks may make themselves (`State::ticks_left`), if any are left: the
/// branch it returns is taken when none are. Uses R0 and the flags.
fn count_a_tick(e: &mut Emitter) -> usize {
    e.ldr(R0, STATE, offset_of!(State, ticks_left) as i32);
    imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
    let none_left = e.b(Cond::Eq);
    imm(e, Cond::Al, Op::Sub, false, R0, R0, 1);
    e.str(R0, STATE, offset_of!(State, ticks_left) as i32);
    none_left
}

/// Back to the host through the trampoline's `leave`, from wherever the code is (an absolute
/// jump: the code memory is larger than a relative branch reaches).
fn leave(e: &mut Emitter) {
    // ldr pc, [STATE, #leave]
    e.ldr(15, STATE, offset_of!(State, leave) as i32);
}

/// Whether a relative branch at `from` reaches `to` (both addresses).
#[allow(dead_code)]
pub(super) fn reaches(from: usize, to: usize) -> bool {
    let offset = (to as isize).wrapping_sub((from as isize).wrapping_add(8)) as i32;
    (-(1 << 25)..(1 << 25)).contains(&offset)
}

/// The word to point at `to` for the slot at `slot` (both addresses), if it reaches.
pub(super) fn link_site(slot: usize, to: usize) -> Option<usize> {
    reaches(slot, to).then_some(slot)
}

/// A branch from the next word to `target` (an address), on `cond`.
fn branch_to(e: &mut Emitter, layout: Layout, cond: Cond, target: usize) {
    let from = layout.at + 4 * e.here();
    e.emit((cond as u32) << 28 | 0x0a00_0000 | (((target.wrapping_sub(from + 8)) as u32) >> 2) & 0x00ff_ffff);
}

/// The branch `word` at `slot` (an address) pointed at `target`, its condition kept.
#[allow(dead_code)]
pub(super) fn retarget(word: u32, slot: usize, target: usize) -> u32 {
    word & 0xff00_0000 | (((target.wrapping_sub(slot + 8)) as u32) >> 2) & 0x00ff_ffff
}

/// The block at guest address `pc` (in the fixed RAM mapping) whose words are `words` (as many as
/// could be read), for `layout`, or None when its first instruction has no translation.
pub(super) fn compile(pc: u32, words: &[u32], layout: Layout) -> Option<Compiled> {
    let count = words.iter().take(MAX_INSTRUCTIONS).position(|&word| !translated(word) || ends(word));
    let count = match count {
        // A branch it translates ends the block, included.
        Some(at) if translated(words[at]) => at + 1,
        Some(at) => at,
        None => words.len().min(MAX_INSTRUCTIONS),
    };
    if count == 0 {
        return None;
    }
    let words = &words[..count];
    let mut clocks = vec![0];
    for (index, &instruction) in words.iter().enumerate() {
        clocks.push(clocks[index] + crate::clocks(instruction));
    }
    let total = clocks[count];
    let any_floating = words.iter().any(|&word| floating(word));
    let reg_map = RegMap::new(words, any_floating);
    let mut e = Emitter::default();
    // Leaves (branch): the prologue's, with the PC at the block (entered at its start) or left
    // as the host set it (entered in the middle); and (branch, instruction index) before an
    // instruction for the interpreter.
    let (mut not_entered, mut stale, mut resume_not_entered, mut resume_stale) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut exits = Vec::new();
    let mut stubs = Vec::new();
    let mut fpscr_calls = Vec::new();
    // The checks both entries make: MSR[FP] for floating point, then the source, as RAM holds it
    // (a little-endian load of big-endian words).
    let checks = |e: &mut Emitter, not_entered: &mut Vec<usize>, stale: &mut Vec<usize>| {
        if any_floating {
            e.ldr(R0, CPU, CPU_MSR);
            imm(e, Cond::Al, Op::Tst, true, 0, R0, MSR_FP);
            not_entered.push(e.b(Cond::Eq));
        }
        e.mov_imm(R3, pc & 0x01ff_ffff);
        e.alu(Op::Add, R3, RAM, R3);
        for (index, &word) in words.iter().enumerate() {
            e.ldr(R0, R3, 4 * index as i32);
            e.mov_imm(R1, word.swap_bytes());
            e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
            stale.push(e.b(Cond::Ne));
        }
    };
    // Entered at its start: within the budget.
    imm(&mut e, Cond::Al, Op::Cmp, true, 0, BUDGET, count as u32);
    not_entered.push(e.b(Cond::Lo));
    checks(&mut e, &mut not_entered, &mut stale);
    if any_floating {
        e.ldr(FPU, STATE, offset_of!(State, fpu) as i32);
    }
    reg_map.load_all(&mut e);
    let mut bodies = Vec::new();
    let mut end = End::Next;
    for (index, &instruction) in words.iter().enumerate() {
        bodies.push(e.here() as u32);
        let address = pc.wrapping_add(4 * index as u32);
        end = if let Some(access) = float_access(instruction) {
            float_memory(&mut e, &reg_map, layout, address, instruction, access, index, &mut exits, &mut stubs);
            End::Next
        } else if let Some(operation) = float_operation(instruction) {
            float_code(&mut e, &reg_map, instruction, operation, layout.helper, index, &mut exits, &mut fpscr_calls);
            End::Next
        } else if floating(instruction) {
            call_helper(&mut e, &reg_map, layout.helper, instruction, index, &mut exits);
            End::Next
        } else {
            instruction_code(&mut e, &reg_map, address, instruction, index, &mut exits, &mut stubs)
        };
    }
    // The whole block ran; flags are left alone for the branch's condition below.
    e.add_imm(LAG, LAG, total, R0);
    imm(&mut e, Cond::Al, Op::Sub, false, BUDGET, BUDGET, count as u32);
    imm(&mut e, Cond::Al, Op::Add, false, RAN, RAN, count as u32);
    reg_map.flush_dirty(&mut e);
    // The devices catch up at a branch once the slice's clocks have passed: the PC where it goes, then back.
    let ends_slice = if matches!(end, End::Next) {
        None
    } else {
        e.mov_imm(R0, crate::SLICE);
        e.alu_shifted(Cond::Al, Op::Cmp, true, 0, LAG, R0, Shift::Lsl(0));
        Some(e.b(Cond::Ge))
    };
    let after_slice_check = e.here();
    // Slots: (branch, target address).
    let mut slots = Vec::new();
    match end {
        End::Next => slots.push((e.b(Cond::Al), pc.wrapping_add(4 * count as u32))),
        End::Static(target) => slots.push((e.b(Cond::Al), target)),
        End::InterruptsOn { .. } => unreachable!("mtmsr is not translated for A32"),
        // The idle loop branching back: the laps up to the catch-up counted instead of run,
        // as `GameCube::run_slice` counts them (nothing can change the word it waits on before
        // then); the next lap then reaches the catch-up.
        End::Conditional { taken, fall } if taken == pc && idle_loop(words) => {
            imm(&mut e, Cond::Al, Op::Cmp, true, 0, R2, 0);
            slots.push((e.b(Cond::Eq), fall));
            e.mov_imm(R0, crate::SLICE - 1);
            e.alu(Op::Sub, R0, R0, LAG);
            e.mov_imm(R1, total);
            e.udiv(R0, R0, R1);
            imm(&mut e, Cond::Al, Op::Mov, false, R1, 0, 3);
            e.udiv(R1, BUDGET, R1);
            e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
            e.alu_shifted(Cond::Hi, Op::Mov, false, R0, 0, R1, Shift::Lsl(0));
            e.mov_imm(R1, total);
            e.mul(R1, R0, R1);
            e.alu(Op::Add, LAG, LAG, R1);
            e.alu_shifted(Cond::Al, Op::Add, false, R1, R0, R0, Shift::Lsl(1));
            e.alu(Op::Sub, BUDGET, BUDGET, R1);
            e.alu(Op::Add, RAN, RAN, R1);
            branch_to(&mut e, layout, Cond::Al, layout.at);
        }
        End::Conditional { taken, fall } => {
            imm(&mut e, Cond::Al, Op::Cmp, true, 0, R2, 0);
            slots.push((e.b(Cond::Ne), taken));
            slots.push((e.b(Cond::Al), fall));
        }
        End::Indirect { fall } => {
            imm(&mut e, Cond::Al, Op::Cmp, true, 0, R2, 0);
            slots.push((e.b(Cond::Eq), fall));

            // Fast path: lookup TARGET in block_cache.
            // Check TARGET range: 0x8000_0000..0x8180_0000.
            // (TARGET ^ 0x8000_0000) maps 0x8000_0000..0x8180_0000 to 0..0x0180_0000.
            imm(&mut e, Cond::Al, Op::Eor, false, R0, TARGET, 0x8000_0000);
            imm(&mut e, Cond::Al, Op::Cmp, true, 0, R0, 0x0180_0000);
            let not_in_ram = e.b(Cond::Hi);

            // Load block_cache pointer (null when verify mode is active).
            e.ldr(R1, STATE, offset_of!(State, block_cache) as i32);
            imm(&mut e, Cond::Al, Op::Cmp, true, 0, R1, 0);
            let no_cache = e.b(Cond::Eq);

            // Calculate cache slot: (physical >> 2) & (BLOCK_CACHE_SIZE - 1).
            // Each entry is 8 bytes: slot * 8 = slot << 3.
            e.ubfx(R2, R0, 2, 14);
            e.alu_shifted(Cond::Al, Op::Add, false, R1, R1, R2, Shift::Lsl(3));

            // Load BlockCacheEntry: physical at [R1], code at [R1 + 4].
            e.ldr(R2, R1, 0);
            e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R2, R0, Shift::Lsl(0));
            let miss_phys = e.b(Cond::Ne);

            e.ldr(R3, R1, 4);
            imm(&mut e, Cond::Al, Op::Cmp, true, 0, R3, 0);
            let miss_code = e.b(Cond::Eq);

            // Cache hit! Jump directly to the compiled block code.
            e.bx(R3);

            // Slow path: exit through JIT dispatcher.
            e.patch_here(not_in_ram);
            e.patch_here(no_cache);
            e.patch_here(miss_phys);
            e.patch_here(miss_code);

            e.str(TARGET, CPU, CPU_PC);
            imm(&mut e, Cond::Al, Op::Mov, false, R1, 0, 0);
            e.str(R1, STATE, offset_of!(State, slot) as i32);
            imm(&mut e, Cond::Al, Op::Mov, false, R0, 0, NEXT);
            leave(&mut e);
        }
    }
    if let Some(ends_slice) = ends_slice {
        e.patch_here(ends_slice);
        // A catch-up the devices have nothing to do at: the clocks are owed to them and the block goes on.
        e.mov_imm(R0, crate::QUIET_TICK);
        e.alu_shifted(Cond::Al, Op::Cmp, true, 0, LAG, R0, Shift::Lsl(0));
        let too_many = e.b(Cond::Gt);
        let ticks_spent = count_a_tick(&mut e);
        e.ldr(R0, STATE, offset_of!(State, pending) as i32);
        e.alu(Op::Add, R0, R0, LAG);
        e.str(R0, STATE, offset_of!(State, pending) as i32);
        imm(&mut e, Cond::Al, Op::Mov, false, LAG, 0, 0);
        let back = e.b(Cond::Al);
        e.patch(back, after_slice_check);
        // The last instruction reached the catch-up: the PC where it goes.
        e.patch_here(ticks_spent);
        e.patch_here(too_many);
        match end {
            End::Next | End::InterruptsOn { .. } => unreachable!("no catch-up without a branch"),
            End::Static(target) => e.mov_imm(R0, target),
            End::Conditional { taken, fall } => {
                e.mov_imm(R0, fall);
                e.mov_imm(R1, taken);
                imm(&mut e, Cond::Al, Op::Cmp, true, 0, R2, 0);
                e.alu_shifted(Cond::Ne, Op::Mov, false, R0, 0, R1, Shift::Lsl(0));
            }
            End::Indirect { fall } => {
                e.mov_imm(R0, fall);
                imm(&mut e, Cond::Al, Op::Cmp, true, 0, R2, 0);
                e.alu_shifted(Cond::Ne, Op::Mov, false, R0, 0, TARGET, Shift::Lsl(0));
            }
        }
        e.str(R0, CPU, CPU_PC);
        imm(&mut e, Cond::Al, Op::Mov, false, R0, 0, CAUGHT_UP_BOUNDARY);
        leave(&mut e);
    }
    // Each slot first leaves with the PC at its target and its own address in the state.
    for (slot, target) in slots {
        e.patch_here(slot);
        e.mov_imm(R0, target);
        e.str(R0, CPU, CPU_PC);
        e.mov_imm(R1, (layout.at + 4 * slot) as u32);
        e.str(R1, STATE, offset_of!(State, slot) as i32);
        imm(&mut e, Cond::Al, Op::Mov, false, R0, 0, NEXT);
        leave(&mut e);
    }
    // Entered in the middle, at the state's `resume`: the rest within the budget, then the
    // counters moved back as if the instructions before had run, so every count below holds.
    // After the block's own code, which runs far more often.
    let resume = e.here() as u32;
    e.ldr(R0, STATE, offset_of!(State, skipped) as i32);
    e.alu(Op::Add, R2, BUDGET, R0);
    imm(&mut e, Cond::Al, Op::Cmp, true, 0, R2, count as u32);
    resume_not_entered.push(e.b(Cond::Lo));
    checks(&mut e, &mut resume_not_entered, &mut resume_stale);
    e.ldr(R0, STATE, offset_of!(State, skipped) as i32);
    e.ldr(R1, STATE, offset_of!(State, skipped_clocks) as i32);
    e.alu(Op::Add, BUDGET, BUDGET, R0);
    e.alu(Op::Sub, RAN, RAN, R0);
    e.alu(Op::Sub, LAG, LAG, R1);
    e.ldr(R12, STATE, offset_of!(State, resume) as i32);
    if any_floating {
        e.ldr(FPU, STATE, offset_of!(State, fpu) as i32);
    }
    reg_map.load_all(&mut e);
    e.bx(R12);
    // The prologues' refusals: at the start with the PC at the block, in the middle as it is.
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
            e.mov_imm(R0, pc);
            e.str(R0, CPU, CPU_PC);
        }
        imm(&mut e, Cond::Al, Op::Mov, false, R0, 0, reason);
        leave(&mut e);
    }
    // Each catch-up (before instruction `index`, after the one before it) and each exit (before
    // instruction `index`, for the interpreter): two words that name the index and the reason,
    // and a routine they share that counts the instructions before it and their clocks (from a
    // table after it) and leaves with the PC at it.
    for stub in stubs {
        outside_ram(&mut e, &reg_map, layout, stub, &mut exits);
    }
    let mut leaves = Vec::new();
    for (branch, index) in exits {
        e.patch_here(branch);
        imm(&mut e, Cond::Al, Op::Mov, false, R0, 0, index as u32);
        imm(&mut e, Cond::Al, Op::Mov, false, R3, 0, LEFT);
        leaves.push(e.b(Cond::Al));
    }
    if !leaves.is_empty() {
        for branch in leaves {
            e.patch_here(branch);
        }
        reg_map.flush_dirty(&mut e);
        e.mov_imm(R1, pc);
        e.alu_shifted(Cond::Al, Op::Add, false, R1, R1, R0, Shift::Lsl(2));
        e.str(R1, CPU, CPU_PC);
        let table = e.here() + 9;
        e.mov_imm(R2, (layout.at + 4 * table) as u32);
        e.ldr_lsl(R2, R2, R0, 2);
        e.alu(Op::Add, LAG, LAG, R2);
        e.alu(Op::Sub, BUDGET, BUDGET, R0);
        e.alu(Op::Add, RAN, RAN, R0);
        e.mov(R0, R3);
        // Padded so that the table is where the address above says.
        while e.here() < table - 1 {
            e.emit(0xe320_f000);
        }
        leave(&mut e);
        assert_eq!(e.here(), table, "the clocks' table moved");
        for &value in &clocks {
            e.emit(value);
        }
    }
        if !fpscr_calls.is_empty() {
        let stub_at = e.here();
        for call in fpscr_calls {
            e.patch(call, stub_at);
        }
        emit_fpscr_stub(&mut e);
    }

    Some(Compiled { code: e.code, instructions: count, clocks, bodies, resume, flags_dead: false })
}

/// Where lane results wait (d16, d17) until every check passed; caller-saved, as d0-d7 are.
const RESULT: u32 = 16;

/// A floating-point operation (`float_operation`). Arithmetic and compares run here when their
/// inputs are finite (and not NaN), FPSCR rounds to nearest, a divisor is not zero and each
/// result is an exact zero or a normal number of its precision: then the FPU would set nothing
/// but FI, FR, XX (with FX on its first raise) and the result's class. Otherwise, before anything
/// is written, the helper runs the instruction.
fn float_code(e: &mut Emitter, reg_map: &RegMap, instruction: u32, operation: FloatOperation, helper: usize, index: usize, exits: &mut Vec<(usize, usize)>, fpscr_calls: &mut Vec<usize>) {
    let (d, a, b, c) = ((instruction >> 21) & 31, (instruction >> 16) & 31, (instruction >> 11) & 31, (instruction >> 6) & 31);
    let mut slow = Vec::new();
    match operation {
        FloatOperation::Sign { paired, xo } => {
            for lane in 0..if paired { 2 } else { 1 } {
                e.ldr(R0, FPU, fpr(b, lane, true));
                match xo {
                    40 => imm(e, Cond::Al, Op::Eor, false, R0, R0, 0x8000_0000),
                    136 => imm(e, Cond::Al, Op::Orr, false, R0, R0, 0x8000_0000),
                    264 => imm(e, Cond::Al, Op::Bic, false, R0, R0, 0x8000_0000),
                    _ => {}
                }
                e.ldr(R1, FPU, fpr(b, lane, false));
                e.str(R1, FPU, fpr(d, lane, false));
                e.str(R0, FPU, fpr(d, lane, true));
            }
        }
        FloatOperation::Merge { a_lane, b_lane } => {
            e.vldr_double(1, FPU, fpr(a, a_lane, false));
            e.vldr_double(2, FPU, fpr(b, b_lane, false));
            e.vstr_double(1, FPU, fpr(d, 0, false));
            e.vstr_double(2, FPU, fpr(d, 1, false));
        }
        FloatOperation::Compare { lane } => {
            e.vldr_double(1, FPU, fpr(a, lane, false));
            e.vldr_double(2, FPU, fpr(b, lane, false));
            e.vcmp_double(1, 2);
            e.vmrs_flags();
            slow.push(e.b(Cond::Vs));
            imm(e, Cond::Al, Op::Mov, false, R0, 0, 2);
            imm(e, Cond::Mi, Op::Mov, false, R0, 0, 8);
            imm(e, Cond::Gt, Op::Mov, false, R0, 0, 4);
            // CR field crfD (the FPU's set_cr) and FPSCR's FPCC.
            let shift = 28 - 4 * (d >> 2);
            e.ldr(R1, CPU, CPU_CR);
            logic_imm(e, Op::Bic, R1, R1, 15 << shift);
            e.alu_shifted(Cond::Al, Op::Orr, false, R1, R1, R0, Shift::Lsl(shift));
            e.str(R1, CPU, CPU_CR);
            e.ldr(R1, FPU, FPSCR);
            imm(e, Cond::Al, Op::Bic, false, R1, R1, 0xf000);
            e.alu_shifted(Cond::Al, Op::Orr, false, R1, R1, R0, Shift::Lsl(12));
            e.str(R1, FPU, FPSCR);
        }
        FloatOperation::Select { paired } => {
            for lane in 0..if paired { 2 } else { 1 } {
                e.vldr_double(1, FPU, fpr(a, lane, false));
                e.vcmp_double_zero(1);
                e.vldr_double(2, FPU, fpr(c, lane, false));
                e.vldr_double(3, FPU, fpr(b, lane, false));
                e.vmrs_flags();
                e.vmov_double_cond(Cond::Ge, 3, 2);
                e.vstr_double(3, FPU, fpr(d, lane, false));
            }
        }
        FloatOperation::Arithmetic { kind, operation } => {
            arithmetic(e, kind, operation, (a, b, c), &mut slow);
            let class = if (kind, operation) == (Precision::Paired, 11) { RESULT + 1 } else { RESULT };
            e.vmov_from_double(R0, R1, class);
            fpscr_calls.push(e.bl(Cond::Al));
            match kind {
                Precision::Double => e.vstr_double(RESULT, FPU, fpr(d, 0, false)),
                Precision::Single => {
                    e.vstr_double(RESULT, FPU, fpr(d, 0, false));
                    e.vstr_double(RESULT, FPU, fpr(d, 1, false));
                }
                Precision::Paired => {
                    e.vstr_double(RESULT, FPU, fpr(d, 0, false));
                    e.vstr_double(RESULT + 1, FPU, fpr(d, 1, false));
                }
            }
        }
    }
    if !slow.is_empty() {
        let done = e.b(Cond::Al);
        for branch in slow {
            e.patch_here(branch);
        }
        call_helper(e, reg_map, helper, instruction, index, exits);
        e.patch_here(done);
    }
}

/// The values of an arithmetic operation into RESULT (lane 0) and RESULT + 1 (lane 1, paired),
/// with FI and FR of their rounding to single in r2, or branches to `slow`.
fn emit_fpscr_stub(e: &mut Emitter) {
    e.ldr(R3, FPU, FPSCR);
    logic_imm(e, Op::Bic, R3, R3, FI | FR | 0x1f000);
    e.alu(Op::Orr, R3, R3, R2);
    e.alu_shifted(Cond::Al, Op::Orr, true, R0, R0, R1, Shift::Lsl(1));
    imm(e, Cond::Ne, Op::Mov, false, R0, 0, 0x4000);
    imm(e, Cond::Eq, Op::Mov, false, R0, 0, 0x2000);
    imm(e, Cond::Al, Op::Tst, true, 0, R1, 0x8000_0000);
    imm(e, Cond::Ne, Op::Add, false, R0, R0, 0x0001_0000);
    imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0x0001_4000);
    imm(e, Cond::Eq, Op::Mov, false, R0, 0, 0x8000);
    e.alu(Op::Orr, R3, R3, R0);
    imm(e, Cond::Al, Op::Tst, true, 0, R2, FI);
    let exact = e.b(Cond::Eq);
    imm(e, Cond::Al, Op::Tst, true, 0, R3, XX);
    imm(e, Cond::Eq, Op::Orr, false, R3, R3, FX);
    imm(e, Cond::Al, Op::Orr, false, R3, R3, XX);
    imm(e, Cond::Al, Op::Bic, false, R3, R3, VX | FEX);
    e.mov_imm(R0, INVALID);
    e.alu_shifted(Cond::Al, Op::Tst, true, 0, R3, R0, Shift::Lsl(0));
    imm(e, Cond::Ne, Op::Orr, false, R3, R3, VX);
    e.alu_shifted(Cond::Al, Op::And, false, R0, R3, R3, Shift::Lsr(22));
    imm(e, Cond::Al, Op::Tst, true, 0, R0, 0xf8);
    imm(e, Cond::Ne, Op::Orr, false, R3, R3, FEX);
    e.patch_here(exact);
    e.str(R3, FPU, FPSCR);
    e.bx(14);
}

fn arithmetic(e: &mut Emitter, kind: Precision, operation: u32, (a, b, c): (u32, u32, u32), slow: &mut Vec<usize>) {
    // Round to nearest only.
    e.ldr(R0, FPU, FPSCR);
    imm(e, Cond::Al, Op::Tst, true, 0, R0, 3);
    slow.push(e.b(Cond::Ne));
    imm(e, Cond::Al, Op::Mov, false, R2, 0, 0);
    e.mov_imm(R3, 0x7ff0_0000);
    // A finite input (exponent not all ones) in d`register` from lane `lane` of FPR `n`.
    let input = |e: &mut Emitter, register: u32, n: u32, lane: u32, slow: &mut Vec<usize>| {
        e.ldr(R0, FPU, fpr(n, lane, true));
        e.alu_shifted(Cond::Al, Op::Bic, true, R0, R3, R0, Shift::Lsl(0));
        slow.push(e.b(Cond::Eq));
        e.vldr_double(register, FPU, fpr(n, lane, false));
    };
    // (operation, a lane, b lane, c lane, result) for each value computed; ps_sum's other lane
    // is a copy.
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
                // Not by zero (either sign).
                e.ldr(R0, FPU, fpr(b, b_lane, false));
                e.ldr(R1, FPU, fpr(b, b_lane, true));
                e.alu_shifted(Cond::Al, Op::Orr, true, R0, R0, R1, Shift::Lsl(1));
                slow.push(e.b(Cond::Eq));
                e.vfp_double(Vfp::Div, 0, 1, 2);
            }
            20 => e.vfp_double(Vfp::Sub, 0, 1, 2),
            21 => e.vfp_double(Vfp::Add, 0, 1, 2),
            25 => e.vfp_double(Vfp::Mul, 0, 1, 3),
            _ => {
                // a * c + b, or - b, rounded once; the negated forms after.
                if calc & 1 == 0 {
                    e.vneg_double(0, 2);
                } else {
                    e.vmov_double(0, 2);
                }
                e.vfma_double(0, 1, 3);
                if calc >= 30 {
                    e.vneg_double(0, 0);
                }
            }
        }
        // A zero, exact: no rounding.
        e.vmov_double(result, 0);
        e.vcmp_double_zero(0);
        e.vmrs_flags();
        let zero = e.b(Cond::Eq);
        if kind == Precision::Double {
            // A normal double: exponent neither 0 nor all ones.
            e.vmov_from_double(R0, R1, 0);
            e.ubfx(R0, R1, 20, 11);
            imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
            slow.push(e.b(Cond::Eq));
            e.mov_imm(R1, 0x7ff);
            e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R0, R1, Shift::Lsl(0));
            slow.push(e.b(Cond::Eq));
            e.patch_here(zero);
            continue;
        }
        // Rounded to single (s8): a normal single, exponent neither 0 nor 255.
        e.vcvt_single_double(8, 0);
        e.vmov_from_single(R0, 8);
        e.ubfx(R0, R0, 23, 8);
        imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
        slow.push(e.b(Cond::Eq));
        imm(e, Cond::Al, Op::Cmp, true, 0, R0, 255);
        slow.push(e.b(Cond::Eq));
        e.vcvt_double_single(result, 8);
        // FI when it differs from the value, FR when it is larger in magnitude.
        e.vcmp_double(result, 0);
        e.vmrs_flags();
        imm(e, Cond::Ne, Op::Orr, false, R2, R2, FI);
        e.vabs_double(6, result);
        e.vabs_double(7, 0);
        e.vcmp_double(6, 7);
        e.vmrs_flags();
        imm(e, Cond::Gt, Op::Orr, false, R2, R2, FR);
        e.patch_here(zero);
    }
    // ps_sum's copied lane, read before anything is written.
    match (kind, operation) {
        (Precision::Paired, 10) => e.vldr_double(RESULT + 1, FPU, fpr(c, 1, false)),
        (Precision::Paired, 11) => {
            e.vldr_double(RESULT, FPU, fpr(c, 0, false));
        }
        _ => {}
    }
}

/// A call of `helper(machine, instruction)`, which runs the instruction or returns nonzero
/// (before changing anything) for the interpreter to.
fn call_helper(e: &mut Emitter, reg_map: &RegMap, helper: usize, instruction: u32, index: usize, exits: &mut Vec<(usize, usize)>) {
    reg_map.flush_dirty(e);
    e.ldr(R0, STATE, offset_of!(State, machine) as i32);
    e.mov_imm(R1, instruction);
    e.mov_imm(12, helper as u32);
    e.blx(12);
    imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
    exits.push((e.b(Cond::Ne), index));
    reg_map.load_all(e);
}

/// `op rd, rn, #value`, the value an A32 immediate (else the code would silently lack it).
fn imm(e: &mut Emitter, cond: Cond, op: Op, set: bool, rd: Reg, rn: Reg, value: u32) {
    assert!(e.alu_imm(cond, op, set, rd, rn, value), "{value:#x} is no A32 immediate");
}

/// `rd = op(rn, value)` for a logical op, through r1 when the value is not an immediate.
fn logic_imm(e: &mut Emitter, op: Op, rd: Reg, rn: Reg, value: u32) {
    if !e.alu_imm(Cond::Al, op, false, rd, rn, value) {
        e.mov_imm(R1, value);
        e.alu(op, rd, rn, R1);
    }
}

/// Sets CR field `field` from the flags of a compare just made (signed or not), with XER's SO.
fn compare_field(e: &mut Emitter, field: u32, signed: bool) {
    imm(e, Cond::Al, Op::Mov, false, R2, 0, 0);
    imm(e, if signed { Cond::Lt } else { Cond::Lo }, Op::Mov, false, R2, 0, 8);
    imm(e, if signed { Cond::Gt } else { Cond::Hi }, Op::Mov, false, R2, 0, 4);
    imm(e, Cond::Eq, Op::Mov, false, R2, 0, 2);
    e.ldr(R3, CPU, CPU_XER);
    e.alu_shifted(Cond::Al, Op::Orr, false, R2, R2, R3, Shift::Lsr(31));
    let shift = 28 - 4 * field;
    e.ldr(R3, CPU, CPU_CR);
    logic_imm(e, Op::Bic, R3, R3, 15 << shift);
    e.alu_shifted(Cond::Al, Op::Orr, false, R3, R3, R2, Shift::Lsl(shift));
    e.str(R3, CPU, CPU_CR);
}

/// CR0 from `value` compared with 0, as record forms set it.
fn record(e: &mut Emitter, value: Reg) {
    imm(e, Cond::Al, Op::Cmp, true, 0, value, 0);
    compare_field(e, 0, true);
}

/// r0 = rA (0 for r0) + `offset`; r1 = its offset into RAM, or a branch to the exit of instruction
/// `index` when `size` bytes there are not wholly in the fixed RAM mapping.
fn checked_address(e: &mut Emitter, reg_map: &RegMap, a: u32, offset: Offset, size: u32, index: usize, exits: &mut Vec<(usize, usize)>) {
    match offset {
        Offset::Register(b) => {
            let src_b = reg_map.read(e, b, R0);
            if a != 0 {
                let src_a = reg_map.read(e, a, R1);
                e.alu(Op::Add, R0, src_a, src_b);
            } else if src_b != R0 {
                e.mov(R0, src_b);
            }
        }
        Offset::Constant(value) if a == 0 => e.mov_imm(R0, value),
        Offset::Constant(value) => {
            let src_a = reg_map.read(e, a, R0);
            e.add_imm(R0, src_a, value, R1);
        }
    }
    imm(e, Cond::Al, Op::Sub, false, R1, R0, 0x8000_0000);
    imm(e, Cond::Al, Op::Cmp, true, 0, R1, RAM_SIZE);
    exits.push((e.b(Cond::Hs), index));
    if size > 1 {
        imm(e, Cond::Al, Op::Add, false, R2, R1, size);
        imm(e, Cond::Al, Op::Cmp, true, 0, R2, RAM_SIZE);
        exits.push((e.b(Cond::Hi), index));
    }
}

/// r0 (low), r3 (high) = the double a single's bits in r2 widen to, as `widen_single` has it:
/// exact, NaNs and infinities kept bit for bit, denormals through the VFP.
fn widen(e: &mut Emitter) {
    e.ubfx(R3, R2, 23, 8);
    imm(e, Cond::Al, Op::Cmp, true, 0, R3, 0);
    let denormal = e.b(Cond::Eq);
    imm(e, Cond::Al, Op::Cmp, true, 0, R3, 255);
    imm(e, Cond::Ne, Op::Add, false, R3, R3, 896);
    imm(e, Cond::Eq, Op::Mov, false, R3, 0, 0x700);
    imm(e, Cond::Eq, Op::Orr, false, R3, R3, 0xff);
    e.alu_shifted(Cond::Al, Op::Mov, false, R3, 0, R3, Shift::Lsl(20));
    imm(e, Cond::Al, Op::And, false, R12, R2, 0x8000_0000);
    e.alu(Op::Orr, R3, R3, R12);
    e.ubfx(R12, R2, 3, 20);
    e.alu(Op::Orr, R3, R3, R12);
    e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, R2, Shift::Lsl(29));
    let done = e.b(Cond::Al);
    e.patch_here(denormal);
    e.vmov_to_single(2, R2);
    e.vcvt_double_single(0, 2);
    e.vmov_from_single(R0, 0);
    e.vmov_from_single(R3, 1);
    e.patch_here(done);
}

/// r2 = the single lane `lane` of FPR `n` rounds to (as Rust's `as f32`, by the host's
/// round-to-nearest).
fn narrow(e: &mut Emitter, n: u32, lane: u32) {
    e.ldr(R2, FPU, fpr(n, lane, false));
    e.ldr(R3, FPU, fpr(n, lane, true));
    e.vmov_to_single(0, R2);
    e.vmov_to_single(1, R3);
    e.vcvt_single_double(2, 0);
    e.vmov_from_single(R2, 2);
}

/// A floating-point load or store (`float_access`), its address checked; a quantized one whose
/// GQR names another format calls the helper instead.
fn float_memory(
    e: &mut Emitter,
    reg_map: &RegMap,
    layout: Layout,
    address: u32,
    instruction: u32,
    (kind, load, update, offset): (Float, bool, bool, Offset),
    index: usize,
    exits: &mut Vec<(usize, usize)>,
    stubs: &mut Vec<OutsideRam>,
) {
    let helper = layout.helper;
    let (d, a) = ((instruction >> 21) & 31, (instruction >> 16) & 31);
    let mut other_format = None;
    if let Float::Quantized { gqr: n, .. } = kind {
        e.ldr(R2, CPU, gqr(n));
        // The load format (bits 16-18) or the store format (bits 0-2): 0 is float.
        e.mov_imm(R3, if load { 7 << 16 } else { 7 });
        e.alu_shifted(Cond::Al, Op::Tst, true, 0, R2, R3, Shift::Lsl(0));
        other_format = Some(e.b(Cond::Ne));
    }
    let size = match kind {
        Float::Double => 8,
        Float::Quantized { one: false, .. } => 8,
        _ => 4,
    };
    let mut outside = Vec::new();
    checked_address(e, reg_map, a, offset, size, index, if load { exits } else { &mut outside });
    if update {
        if let Some(host_a) = reg_map.mapping[a as usize] {
            e.mov(host_a, R0);
        } else {
            e.str(R0, CPU, gpr(a));
        }
    }
    e.alu(Op::Add, R1, RAM, R1);
    match (kind, load) {
        (Float::Single, true) => {
            e.ldr(R2, R1, 0);
            e.rev(R2, R2);
            widen(e);
            for lane in 0..2 {
                e.str(R0, FPU, fpr(d, lane, false));
                e.str(R3, FPU, fpr(d, lane, true));
            }
        }
        (Float::Double, true) => {
            e.ldr(R2, R1, 0);
            e.ldr(R3, R1, 4);
            e.rev(R2, R2);
            e.rev(R3, R3);
            e.str(R3, FPU, fpr(d, 0, false));
            e.str(R2, FPU, fpr(d, 0, true));
        }
        (Float::Quantized { one, .. }, true) => {
            for lane in 0..if one { 1 } else { 2 } {
                e.ldr(R2, R1, 4 * lane as i32);
                e.rev(R2, R2);
                widen(e);
                e.str(R0, FPU, fpr(d, lane, false));
                e.str(R3, FPU, fpr(d, lane, true));
            }
            if one {
                imm(e, Cond::Al, Op::Mov, false, R0, 0, 0);
                e.mov_imm(R3, 0x3ff0_0000);
                e.str(R0, FPU, fpr(d, 1, false));
                e.str(R3, FPU, fpr(d, 1, true));
            }
        }
        (Float::Single, false) => {
            narrow(e, d, 0);
            e.rev(R2, R2);
            e.str(R2, R1, 0);
        }
        (Float::Double, false) => {
            e.ldr(R2, FPU, fpr(d, 0, false));
            e.ldr(R3, FPU, fpr(d, 0, true));
            e.rev(R2, R2);
            e.rev(R3, R3);
            e.str(R3, R1, 0);
            e.str(R2, R1, 4);
        }
        (Float::Word, _) => {
            e.ldr(R2, FPU, fpr(d, 0, false));
            e.rev(R2, R2);
            e.str(R2, R1, 0);
        }
        (Float::Quantized { one, .. }, false) => {
            for lane in 0..if one { 1 } else { 2 } {
                narrow(e, d, lane);
                // A denormal single (exponent 0) is stored as a zero of its sign.
                e.ubfx(R3, R2, 23, 8);
                imm(e, Cond::Al, Op::Cmp, true, 0, R3, 0);
                imm(e, Cond::Eq, Op::And, false, R2, R2, 0x8000_0000);
                e.rev(R2, R2);
                e.str(R2, R1, 4 * lane as i32);
            }
        }
    }
    if !outside.is_empty() {
        stubs.push(OutsideRam { outside, instruction, address, index, reachable: (FIFO, FIFO_SIZE), gather: None, back: e.here() });
    }
    if let Some(branch) = other_format {
        let done = e.b(Cond::Al);
        e.patch_here(branch);
        call_helper(e, reg_map, helper, instruction, index, exits);
        e.patch_here(done);
    }
}

/// A load or store whose address `ram_address` checked: the guest's big-endian bytes swapped
/// to and from the host's order (not for the byte-reversed forms), rA updated after.
fn memory_access(e: &mut Emitter, reg_map: &RegMap, address: u32, instruction: u32, access: Access, index: usize, stubs: &mut Vec<OutsideRam>) {
    let (d, a) = ((instruction >> 21) & 31, (instruction >> 16) & 31);
    let mut outside = Vec::new();
    let offset = if access.indexed { Offset::Register((instruction >> 11) & 31) } else { Offset::Constant(instruction as i16 as i32 as u32) };
    checked_address(e, reg_map, a, offset, access.size, index, &mut outside);
    if access.load {
        if let Some(host_d) = reg_map.mapping[d as usize] {
            match access.size {
                4 => {
                    e.ldr_reg(host_d, RAM, R1);
                    if !access.reversed {
                        e.rev(host_d, host_d);
                    }
                }
                1 => e.ldrb_reg(host_d, RAM, R1),
                _ => {
                    e.ldrh_reg(host_d, RAM, R1);
                    if !access.reversed {
                        e.rev16(host_d, host_d);
                    }
                    if access.signed {
                        e.sxth(host_d, host_d);
                    }
                }
            }
        } else {
            match access.size {
                4 => {
                    e.ldr_reg(R2, RAM, R1);
                    if !access.reversed {
                        e.rev(R2, R2);
                    }
                }
                1 => e.ldrb_reg(R2, RAM, R1),
                _ => {
                    // Zero-extended, so swapping both halves leaves the top one 0.
                    e.ldrh_reg(R2, RAM, R1);
                    if !access.reversed {
                        e.rev16(R2, R2);
                    }
                    if access.signed {
                        e.sxth(R2, R2);
                    }
                }
            }
            e.str(R2, CPU, gpr(d));
        }
    } else {
        let src_d = reg_map.read(e, d, R2);
        match access.size {
            4 => {
                if !access.reversed {
                    e.rev(R2, src_d);
                    e.str_reg(R2, RAM, R1);
                } else {
                    e.str_reg(src_d, RAM, R1);
                }
            }
            1 => e.strb_reg(src_d, RAM, R1),
            _ => {
                if !access.reversed {
                    e.rev16(R2, src_d);
                    e.strh_reg(R2, RAM, R1);
                } else {
                    e.strh_reg(src_d, RAM, R1);
                }
            }
        }
    }
    if access.update {
        if let Some(host_a) = reg_map.mapping[a as usize] {
            e.mov(host_a, R0);
        } else {
            e.str(R0, CPU, gpr(a));
        }
    }
    let reachable = if access.load { (DEVICES, DEVICES_SIZE) } else { (FIFO, FIFO_SIZE) };
    stubs.push(OutsideRam { outside, instruction, address, index, reachable, gather: None, back: e.here() });
}

/// Where a load or store found its address (r0) outside RAM: one within what it may reach, or in the
/// fake virtual memory, runs in the interpreter's code (`Layout::interpret`, which refuses while blocks are verified); any other leaves
/// before the instruction.
fn outside_ram(e: &mut Emitter, reg_map: &RegMap, layout: Layout, stub: OutsideRam, exits: &mut Vec<(usize, usize)>) {
    let OutsideRam { outside, instruction, address, index, reachable, back, .. } = stub;
    // The checks' branches: the first (not in RAM) here, the second (across RAM's end) out.
    let mut branches = outside.into_iter().map(|(branch, _)| branch);
    if let Some(branch) = branches.next() {
        e.patch_here(branch);
    }
    let across: Vec<usize> = branches.collect();
    e.mov_imm(R1, reachable.0);
    e.alu(Op::Sub, R1, R0, R1);
    e.mov_imm(R2, reachable.1);
    e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R1, R2, Shift::Lsl(0));
    let within = e.b(Cond::Lo);
    e.mov_imm(R1, FAKE_VMEM);
    e.alu(Op::Sub, R1, R0, R1);
    e.mov_imm(R2, FAKE_VMEM_SIZE);
    e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R1, R2, Shift::Lsl(0));
    exits.push((e.b(Cond::Hs), index));
    e.patch_here(within);
    reg_map.flush_dirty(e);
    e.ldr(R0, STATE, offset_of!(State, machine) as i32);
    e.mov_imm(R1, instruction);
    e.mov_imm(R2, address);
    e.mov_imm(R12, layout.interpret as u32);
    e.blx(R12);
    imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
    exits.push((e.b(Cond::Ne), index));
    reg_map.load_all(e);
    let done = e.b(Cond::Al);
    e.patch(done, back);
    for branch in across {
        exits.push((branch, index));
    }
}

/// XER's CA from the host's carry flag, which the last flag-setting instruction left.
fn store_carry(e: &mut Emitter) {
    e.ldr(R3, CPU, CPU_XER);
    logic_imm(e, Op::Bic, R3, R3, XER_CA);
    imm(e, Cond::Hs, Op::Orr, false, R3, R3, XER_CA);
    e.str(R3, CPU, CPU_XER);
}

/// The host's carry flag from XER's CA (bit 29, the last one shifted out).
fn load_carry(e: &mut Emitter) {
    e.ldr(R3, CPU, CPU_XER);
    e.alu_shifted(Cond::Al, Op::Mov, true, R3, 0, R3, Shift::Lsr(30));
}

/// Whether a conditional branch is taken, into r2 (1 or 0): CTR counted down unless BO says
/// not, then BO's tests of CTR and of CR bit BI.
fn branch_condition(e: &mut Emitter, bo: u32, bi: u32, decrement: bool) {
    imm(e, Cond::Al, Op::Mov, false, R2, 0, 1);
    if decrement && bo & 4 == 0 {
        e.ldr(R0, CPU, CPU_CTR);
        imm(e, Cond::Al, Op::Sub, true, R0, R0, 1);
        e.str(R0, CPU, CPU_CTR);
        // Taken while CTR is not 0, or when BO asks, while it is.
        imm(e, if bo & 2 != 0 { Cond::Ne } else { Cond::Eq }, Op::Mov, false, R2, 0, 0);
    }
    if bo & 16 == 0 {
        e.ldr(R0, CPU, CPU_CR);
        logic_imm(e, Op::Tst, 0, R0, 0x8000_0000 >> bi);
        imm(e, if bo & 8 != 0 { Cond::Eq } else { Cond::Ne }, Op::Mov, false, R2, 0, 0);
    }
}

/// LR set to the next instruction when a branch asks (taken or not).
fn link(e: &mut Emitter, address: u32, instruction: u32) {
    if instruction & 1 != 0 {
        e.mov_imm(R0, address.wrapping_add(4));
        e.str(R0, CPU, CPU_LR);
    }
}

/// One instruction's code, and how it goes on.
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
        // subfic: simm - rA, CA its carry.
        8 => {
            let src_a = reg_map.read(e, a, R0);
            let dst_d = reg_map.dst(d, R0);
            e.mov_imm(R1, simm);
            e.alu_shifted(Cond::Al, Op::Sub, true, dst_d, R1, src_a, Shift::Lsl(0));
            reg_map.write_back(e, d, dst_d);
            store_carry(e);
        }
        // addic, addic.
        12 | 13 => {
            let src_a = reg_map.read(e, a, R0);
            let dst_d = reg_map.dst(d, R0);
            e.mov_imm(R1, simm);
            e.alu_shifted(Cond::Al, Op::Add, true, dst_d, src_a, R1, Shift::Lsl(0));
            reg_map.write_back(e, d, dst_d);
            store_carry(e);
            if op == 13 {
                record(e, dst_d);
            }
        }
        // mulli
        7 => {
            let src_a = reg_map.read(e, a, R0);
            let dst_d = reg_map.dst(d, R0);
            e.mov_imm(R1, simm);
            e.mul(dst_d, src_a, R1);
            reg_map.write_back(e, d, dst_d);
        }
        // cmpli, cmpi
        10 | 11 => {
            let src_a = reg_map.read(e, a, R0);
            let right = if op == 10 { uimm } else { simm };
            if !e.alu_imm(Cond::Al, Op::Cmp, true, 0, src_a, right) {
                e.mov_imm(R1, right);
                e.alu_shifted(Cond::Al, Op::Cmp, true, 0, src_a, R1, Shift::Lsl(0));
            }
            compare_field(e, d >> 2, op == 11);
        }
        // addi, addis: rA 0 reads as 0.
        14 | 15 => {
            let value = if op == 15 { simm << 16 } else { simm };
            let dst_d = reg_map.dst(d, R0);
            if a == 0 {
                e.mov_imm(dst_d, value);
            } else {
                let src_a = reg_map.read(e, a, R0);
                e.add_imm(dst_d, src_a, value, R1);
            }
            reg_map.write_back(e, d, dst_d);
        }
        // bc, bca, bcl, bcla
        16 => {
            branch_condition(e, d, a, true);
            link(e, address, instruction);
            let taken = if instruction & 2 != 0 { simm & !3 } else { address.wrapping_add(simm & !3) };
            return End::Conditional { taken, fall: address.wrapping_add(4) };
        }
        // b, ba, bl, bla.
        18 => {
            let displacement = (((instruction & 0x03ff_fffc) as i32) << 6 >> 6) as u32;
            let target = if instruction & 2 != 0 { displacement } else { address.wrapping_add(displacement) };
            link(e, address, instruction);
            return End::Static(target);
        }
        // mcrf
        19 if xo(instruction) == 0 => {
            let (to, from) = (d >> 2, a >> 2);
            e.ldr(R0, CPU, CPU_CR);
            e.alu_shifted(Cond::Al, Op::Mov, false, R1, 0, R0, Shift::Lsr(28 - 4 * from));
            imm(e, Cond::Al, Op::And, false, R1, R1, 15);
            logic_imm(e, Op::Bic, R0, R0, 15 << (28 - 4 * to));
            e.alu_shifted(Cond::Al, Op::Orr, false, R0, R0, R1, Shift::Lsl(28 - 4 * to));
            e.str(R0, CPU, CPU_CR);
        }
        // isync
        19 if xo(instruction) == 150 => {}
        // The CR bit operations: bit D from bits A and B.
        19 if xo(instruction) != 16 && xo(instruction) != 528 => {
            let x = xo(instruction);
            e.ldr(R0, CPU, CPU_CR);
            e.alu_shifted(Cond::Al, Op::Mov, false, R1, 0, R0, Shift::Lsr(31 - a));
            e.alu_shifted(Cond::Al, Op::Mov, false, R2, 0, R0, Shift::Lsr(31 - b));
            if x == 417 {
                imm(e, Cond::Al, Op::Eor, false, R2, R2, 1);
            }
            let operation = match x {
                33 | 417 | 449 => Op::Orr,
                129 => Op::Bic,
                193 | 289 => Op::Eor,
                _ => Op::And,
            };
            e.alu(operation, R1, R1, R2);
            if matches!(x, 33 | 225 | 289) {
                imm(e, Cond::Al, Op::Eor, false, R1, R1, 1);
            }
            imm(e, Cond::Al, Op::And, false, R1, R1, 1);
            logic_imm(e, Op::Bic, R0, R0, 0x8000_0000 >> d);
            e.alu_shifted(Cond::Al, Op::Orr, false, R0, R0, R1, Shift::Lsl(31 - d));
            e.str(R0, CPU, CPU_CR);
        }
        // lmw, stmw: words from rD to r31, at an aligned address (else the interpreter's
        // alignment exception), all in RAM.
        46 | 47 => {
            let size = 4 * (32 - d);
            let simm = instruction as i16 as i32 as u32;
            if a == 0 {
                e.mov_imm(R0, simm);
            } else {
                let src_a = reg_map.read(e, a, R0);
                e.add_imm(R0, src_a, simm, R1);
            }
            imm(e, Cond::Al, Op::Tst, true, 0, R0, 3);
            exits.push((e.b(Cond::Ne), index));
            imm(e, Cond::Al, Op::Sub, false, R1, R0, 0x8000_0000);
            e.mov_imm(R2, RAM_SIZE - size);
            e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R1, R2, Shift::Lsl(0));
            exits.push((e.b(Cond::Hi), index));
            e.alu(Op::Add, R3, RAM, R1);
            for (slot, register) in (d..32).enumerate() {
                if op == 46 {
                    e.ldr(R2, R3, 4 * slot as i32);
                    e.rev(R2, R2);
                    if let Some(host_reg) = reg_map.mapping[register as usize] {
                        e.mov(host_reg, R2);
                    } else {
                        e.str(R2, CPU, gpr(register));
                    }
                } else {
                    let src_reg = reg_map.read(e, register, R2);
                    e.rev(R2, src_reg);
                    e.str(R2, R3, 4 * slot as i32);
                }
            }
        }
        // bclr, bcctr (which never counts CTR down): the target read before the condition counts
        // CTR down and before LR is set.
        19 => {
            let to_ctr = xo(instruction) == 528;
            e.ldr(TARGET, CPU, if to_ctr { CPU_CTR } else { CPU_LR });
            logic_imm(e, Op::Bic, TARGET, TARGET, 3);
            branch_condition(e, d, a, !to_ctr);
            link(e, address, instruction);
            return End::Indirect { fall: address.wrapping_add(4) };
        }
        // rlwimi, rlwinm, rlwnm
        20 | 21 | 23 => {
            let mask = crate::cpu::rotate_mask((instruction >> 6) & 31, (instruction >> 1) & 31);
            let src_d = reg_map.read(e, d, R0);
            if op == 23 {
                let src_b = reg_map.read(e, b, R1);
                imm(e, Cond::Al, Op::And, false, R1, src_b, 31);
                imm(e, Cond::Al, Op::Rsb, false, R1, R1, 32);
                e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, src_d, Shift::RorReg(R1));
            } else if b != 0 {
                e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, src_d, Shift::Ror(32 - b));
            } else if src_d != R0 {
                e.mov(R0, src_d);
            }
            logic_imm(e, Op::And, R0, R0, mask);
            if op == 20 {
                let src_a = reg_map.read(e, a, R2);
                logic_imm(e, Op::Bic, R2, src_a, mask);
                e.alu(Op::Orr, R0, R0, R2);
            }
            if let Some(host_a) = reg_map.mapping[a as usize] {
                e.mov(host_a, R0);
            } else {
                e.str(R0, CPU, gpr(a));
            }
            if rc {
                record(e, R0);
            }
        }
        // ori, oris, xori, xoris, andi., andis.
        24..=29 => {
            let value = if op & 1 != 0 { uimm << 16 } else { uimm };
            let src_d = reg_map.read(e, d, R0);
            let dst_a = reg_map.dst(a, R0);
            let operation = match op {
                24 | 25 => Op::Orr,
                26 | 27 => Op::Eor,
                _ => Op::And,
            };
            logic_imm(e, operation, dst_a, src_d, value);
            reg_map.write_back(e, a, dst_a);
            if op >= 28 {
                record(e, dst_a);
            }
        }
        31 => match xo(instruction) {
            // cmp, cmpl
            x @ (0 | 32) => {
                let src_a = reg_map.read(e, a, R0);
                let src_b = reg_map.read(e, b, R1);
                e.alu_shifted(Cond::Al, Op::Cmp, true, 0, src_a, src_b, Shift::Lsl(0));
                compare_field(e, d >> 2, x == 0);
            }
            // The carrying adds and subtracts: rD, and CA from the host's carry (which for a
            // subtraction is the PowerPC's "not borrow" too).
            x @ (8 | 10 | 136 | 138 | 200 | 202 | 232 | 234) => {
                if matches!(x, 136 | 138 | 200 | 202 | 232 | 234) {
                    load_carry(e);
                }
                let src_a = reg_map.read(e, a, R0);
                if src_a != R0 {
                    e.mov(R0, src_a);
                }
                if matches!(x, 8 | 10 | 136 | 138) {
                    let src_b = reg_map.read(e, b, R1);
                    if src_b != R1 {
                        e.mov(R1, src_b);
                    }
                }
                if matches!(x, 232 | 234) {
                    e.mov_imm(R1, u32::MAX);
                }
                if matches!(x, 200 | 232) {
                    e.alu_shifted(Cond::Al, Op::Mvn, false, R0, 0, R0, Shift::Lsl(0));
                }
                let dst_d = reg_map.dst(d, R0);
                match x {
                    8 => e.alu_shifted(Cond::Al, Op::Sub, true, dst_d, R1, R0, Shift::Lsl(0)),
                    10 => e.alu_shifted(Cond::Al, Op::Add, true, dst_d, R0, R1, Shift::Lsl(0)),
                    136 => e.alu_shifted(Cond::Al, Op::Sbc, true, dst_d, R1, R0, Shift::Lsl(0)),
                    200 | 202 => {
                        imm(e, Cond::Al, Op::Adc, true, dst_d, R0, 0);
                    }
                    _ => e.alu_shifted(Cond::Al, Op::Adc, true, dst_d, R0, R1, Shift::Lsl(0)),
                }
                reg_map.write_back(e, d, dst_d);
                store_carry(e);
                if rc {
                    record(e, dst_d);
                }
            }
            // divwu, divw: 0 where the quotient is undefined (by 0, or 0x80000000 by -1), as the
            // interpreter has it.
            x @ (459 | 491) => {
                let src_a = reg_map.read(e, a, R0);
                let src_b = reg_map.read(e, b, R1);
                if src_a != R0 {
                    e.mov(R0, src_a);
                }
                if src_b != R1 {
                    e.mov(R1, src_b);
                }
                let dst_d = reg_map.dst(d, R2);
                if x == 491 {
                    e.sdiv(dst_d, R0, R1);
                    // -1 divides everything but 0x80000000 exactly.
                    imm(e, Cond::Al, Op::Cmn, true, 0, R1, 1);
                    imm(e, Cond::Eq, Op::Cmp, true, 0, R0, 0x8000_0000);
                    imm(e, Cond::Eq, Op::Mov, false, dst_d, 0, 0);
                } else {
                    e.udiv(dst_d, R0, R1);
                }
                // The host's division by 0 gives 0 already; a cmp keeps it explicit.
                imm(e, Cond::Al, Op::Cmp, true, 0, R1, 0);
                imm(e, Cond::Eq, Op::Mov, false, dst_d, 0, 0);
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            // mulhwu, mulhw
            x @ (11 | 75) => {
                let src_a = reg_map.read(e, a, R0);
                let src_b = reg_map.read(e, b, R1);
                if src_a != R0 {
                    e.mov(R0, src_a);
                }
                if src_b != R1 {
                    e.mov(R1, src_b);
                }
                let dst_d = reg_map.dst(d, R3);
                e.mull(x == 75, R2, dst_d, R0, R1);
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            // mfcr
            19 => {
                let dst_d = reg_map.dst(d, R0);
                e.ldr(dst_d, CPU, CPU_CR);
                reg_map.write_back(e, d, dst_d);
            }
            // mtcrf: the fields FXM names, from rS.
            144 => {
                let fields = (instruction >> 12) & 255;
                let mask = (0..8).filter(|field| fields & (0x80 >> field) != 0).fold(0u32, |mask, field| mask | 15 << (28 - 4 * field));
                let src_d = reg_map.read(e, d, R1);
                e.ldr(R0, CPU, CPU_CR);
                e.mov_imm(R2, mask);
                e.alu(Op::Bic, R0, R0, R2);
                e.alu(Op::And, R1, src_d, R2);
                e.alu(Op::Orr, R0, R0, R1);
                e.str(R0, CPU, CPU_CR);
            }
            // Cache and ordering instructions: nothing here.
            54 | 86 | 246 | 278 | 470 | 598 | 854 => {}
            // add, subf, mullw (without OE), neg: rD.
            x @ (266 | 40 | 235 | 104) => {
                let src_a = reg_map.read(e, a, R0);
                let dst_d = reg_map.dst(d, R0);
                match x {
                    266 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Add, dst_d, src_a, src_b);
                    }
                    40 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.alu(Op::Sub, dst_d, src_b, src_a);
                    }
                    235 => {
                        let src_b = reg_map.read(e, b, R1);
                        e.mul(dst_d, src_a, src_b);
                    }
                    _ => {
                        imm(e, Cond::Al, Op::Rsb, false, dst_d, src_a, 0);
                    }
                }
                reg_map.write_back(e, d, dst_d);
                if rc {
                    record(e, dst_d);
                }
            }
            // and, andc, nor, eqv, xor, orc, or, nand, slw, srw, sraw, srawi, extsh, extsb,
            // cntlzw: rA from rS.
            x @ (28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 | 24 | 536 | 792 | 824 | 922 | 954 | 26) => {
                let src_d = reg_map.read(e, d, R0);
                if src_d != R0 {
                    e.mov(R0, src_d);
                }
                if !matches!(x, 824 | 922 | 954 | 26) {
                    let src_b = reg_map.read(e, b, R1);
                    if src_b != R1 {
                        e.mov(R1, src_b);
                    }
                }
                let not = |e: &mut Emitter| e.alu_shifted(Cond::Al, Op::Mvn, false, R0, 0, R0, Shift::Lsl(0));
                match x {
                    28 => e.alu(Op::And, R0, R0, R1),
                    60 => e.alu(Op::Bic, R0, R0, R1),
                    124 => {
                        e.alu(Op::Orr, R0, R0, R1);
                        not(e);
                    }
                    284 => {
                        e.alu(Op::Eor, R0, R0, R1);
                        not(e);
                    }
                    316 => e.alu(Op::Eor, R0, R0, R1),
                    412 => {
                        e.alu_shifted(Cond::Al, Op::Mvn, false, R1, 0, R1, Shift::Lsl(0));
                        e.alu(Op::Orr, R0, R0, R1);
                    }
                    444 => e.alu(Op::Orr, R0, R0, R1),
                    476 => {
                        e.alu(Op::And, R0, R0, R1);
                        not(e);
                    }
                    // sraw by rB's low six bits (32 or more fill with the sign); CA when a
                    // negative value loses one bits, which shifting back finds.
                    792 => {
                        imm(e, Cond::Al, Op::And, false, R1, R1, 63);
                        e.alu_shifted(Cond::Al, Op::Mov, false, R2, 0, R0, Shift::AsrReg(R1));
                        e.alu_shifted(Cond::Al, Op::Mov, false, R3, 0, R2, Shift::LslReg(R1));
                        e.alu_shifted(Cond::Al, Op::Cmp, true, 0, R3, R0, Shift::Lsl(0));
                        imm(e, Cond::Al, Op::Mov, false, R1, 0, 0);
                        imm(e, Cond::Ne, Op::Mov, false, R1, 0, 1);
                        imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
                        imm(e, Cond::Ge, Op::Mov, false, R1, 0, 0);
                        e.ldr(R3, CPU, CPU_XER);
                        logic_imm(e, Op::Bic, R3, R3, XER_CA);
                        e.alu_shifted(Cond::Al, Op::Orr, false, R3, R3, R1, Shift::Lsl(29));
                        e.str(R3, CPU, CPU_XER);
                        e.mov(R0, R2);
                    }
                    // Shifts by rB's low six bits; 32 or more give 0.
                    24 | 536 => {
                        imm(e, Cond::Al, Op::And, false, R1, R1, 63);
                        let shift = if x == 24 { Shift::LslReg(R1) } else { Shift::LsrReg(R1) };
                        e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, R0, shift);
                    }
                    // srawi: CA when a negative value loses one bits.
                    824 => {
                        e.ldr(R3, CPU, CPU_XER);
                        logic_imm(e, Op::Bic, R3, R3, XER_CA);
                        if b != 0 {
                            logic_imm(e, Op::Tst, 0, R0, (1 << b) - 1);
                            imm(e, Cond::Al, Op::Mov, false, R2, 0, 0);
                            imm(e, Cond::Ne, Op::Mov, false, R2, 0, 1);
                            imm(e, Cond::Al, Op::Cmp, true, 0, R0, 0);
                            imm(e, Cond::Ge, Op::Mov, false, R2, 0, 0);
                            e.alu_shifted(Cond::Al, Op::Orr, false, R3, R3, R2, Shift::Lsl(29));
                            e.alu_shifted(Cond::Al, Op::Mov, false, R0, 0, R0, Shift::Asr(b));
                        }
                        e.str(R3, CPU, CPU_XER);
                    }
                    922 => e.sxth(R0, R0),
                    954 => e.sxtb(R0, R0),
                    _ => e.clz(R0, R0),
                }
                if let Some(host_a) = reg_map.mapping[a as usize] {
                    e.mov(host_a, R0);
                } else {
                    e.str(R0, CPU, gpr(a));
                }
                if rc {
                    record(e, R0);
                }
            }
            83 => {
                let dst_d = reg_map.dst(d, R0);
                e.ldr(dst_d, CPU, CPU_MSR);
                reg_map.write_back(e, d, dst_d);
            }
            339 => {
                let spr = spr(instruction);
                let dst_d = reg_map.dst(d, R0);
                if spr == 287 {
                    e.mov_imm(dst_d, 0x0008_3214);
                } else if matches!(spr, 268 | 269) {
                    read_time_base(e, dst_d, spr == 269);
                } else if let Some(offset) = mfspr_offset(spr) {
                    e.ldr(dst_d, CPU, offset);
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
                    logic_imm(e, Op::And, R1, src_d, 0xe000_ff7f);
                    e.str(R1, CPU, CPU_XER);
                } else if let Some(offset) = mtspr_offset(spr) {
                    e.str(src_d, CPU, offset);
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
    use crate::cpu::Cpu;

    const LAYOUT: Layout = Layout { at: 0x1000_0000, helper: 0x1234, interpret: 0x5678, gqrs: [0; 8], code_epoch: 0, fast_devices: true, sticky_inexact: true };

    /// The indexed, update and byte-reversed forms decode as the interpreter runs them.
    #[test]
    fn accesses_decode() {
        let lwzx = access(0x7c64_282e).unwrap(); // lwzx r3,r4,r5
        assert_eq!((lwzx.size, lwzx.load, lwzx.update, lwzx.indexed), (4, true, false, true));
        let stwux = access(0x7c21_016e).unwrap(); // stwux r1,r1,r0
        assert_eq!((stwux.size, stwux.load, stwux.update), (4, false, true));
        let lhbrx = access(0x7c64_2e2c).unwrap(); // lhbrx r3,r4,r5
        assert_eq!((lhbrx.size, lhbrx.reversed, lhbrx.signed), (2, true, false));
        let lha = access(0xa863_fffe).unwrap(); // lha r3,-2(r3)
        assert_eq!((lha.size, lha.signed, lha.indexed), (2, true, false));
        assert!(access(0x7c63_286e).is_none(), "lwzux r3,r3,r5 loads into its base");
        assert!(access(0x7c64_282f).is_none(), "an indexed load with Rc is invalid");
        let mut gpr = [0; 32];
        gpr[4] = 0x8000_1000;
        gpr[5] = 0x20;
        assert_eq!(effective_address(0x7c64_282e, lwzx, &gpr), 0x8000_1020);
        assert_eq!(effective_address(0xa864_fffe, lha, &gpr), 0x8000_0ffe);
    }

    /// Floating-point loads and stores reach what the FPU's execution reads and writes.
    #[test]
    fn floating_accesses() {
        let mut cpu = Cpu::default();
        cpu.gpr[3] = 0x8000_1000;
        cpu.gpr[4] = 0x10;
        // lfs f1,8(r3); stfdu f1,-8(r3); stfsx f1,r3,r4
        assert_eq!(crate::fpu::memory_access(0xc023_0008, &cpu), Some((0x8000_1008, 4, false)));
        assert_eq!(crate::fpu::memory_access(0xdc23_fff8, &cpu), Some((0x8000_0ff8, 8, true)));
        assert_eq!(crate::fpu::memory_access(0x7c23_252e, &cpu), Some((0x8000_1010, 4, true)));
        // psq_l f1,4(r3),0,qr1: GQR1's load format, u16 (5), two of them.
        cpu.spr[913] = 5 << 16;
        assert_eq!(crate::fpu::memory_access(0xe023_1004, &cpu), Some((0x8000_1004, 4, false)));
        // psq_st with W set: one float.
        cpu.spr[913] = 0;
        assert_eq!(crate::fpu::memory_access(0xf023_9004, &cpu), Some((0x8000_1004, 4, true)));
        assert!(floating(0xc023_0008) && floating(0x1022_182a), "lfs and ps_add are the FPU's");
        assert!(!floating(0x1003_27ec), "dcbz_l reaches the locked cache");
        // fadds f1,f2,f3; fmuls f1,f2,f4; fmadd f1,f2,f4,f3; ps_madds0 f1,f2,f4,f3; ps_merge01 f1,f2,f3
        assert_eq!(float_operation(0xec22_182a), Some(FloatOperation::Arithmetic { kind: Precision::Single, operation: 21 }));
        assert_eq!(float_operation(0xec22_0132), Some(FloatOperation::Arithmetic { kind: Precision::Single, operation: 25 }));
        assert_eq!(float_operation(0xfc22_193a), Some(FloatOperation::Arithmetic { kind: Precision::Double, operation: 29 }));
        assert_eq!(float_operation(0x1022_191c), Some(FloatOperation::Arithmetic { kind: Precision::Paired, operation: 14 }));
        assert_eq!(float_operation(0x1022_1c60), Some(FloatOperation::Merge { a_lane: 0, b_lane: 1 }));
        assert_eq!(float_operation(0xec22_182b), None, "fadds. sets CR1: the FPU's");
        assert_eq!(float_operation(0xec22_19aa), None, "fadds with frC set is invalid");
        assert_eq!(float_operation(0xfc01_1000), Some(FloatOperation::Compare { lane: 0 }));
        // fsel f1,f2,f4,f3 (op 63, xo 23); ps_sel f1,f2,f4,f3 (op 4, xo 23)
        assert_eq!(float_operation(0xfc22_20ee), Some(FloatOperation::Select { paired: false }));
        assert_eq!(float_operation(0xfc22_20ef), None, "fsel. with Rc set is handed to interpreter");
        assert_eq!(float_operation(0x1022_20ee), Some(FloatOperation::Select { paired: true }));
        assert_eq!(float_operation(0x1022_20ef), None, "ps_sel. with Rc set is handed to interpreter");
    }

    /// Every instruction `translated` accepts compiles, alone and before a branch: each primary
    /// opcode with every extended opcode, over register fields, Rc and OE and the other bits.
    #[test]
    fn everything_translated_compiles() {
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

    /// The SDK's idle loop is recognised as `GameCube::idle_loop_at` recognises it.
    #[test]
    fn idle_loops() {
        // lwz r0,-0x5d40(r13); cmplwi r0,0; beq -8
        assert!(idle_loop(&[0x800d_a2c0, 0x2800_0000, 0x4182_fff8]));
        assert!(!idle_loop(&[0x800d_a2c0, 0x2800_0000, 0x4082_fff8 & !0x0080_0000]), "a branch that counts CTR");
        assert!(!idle_loop(&[0x800d_a2c0, 0x2803_0000, 0x4182_fff8]), "a compare of another register");
        assert!(!idle_loop(&[0x800d_a2c0, 0x2800_0000]));
    }

    /// A block runs to its branch, included, and stops before an instruction it does not
    /// translate; one starting with such an instruction is not made.
    #[test]
    fn blocks_end_at_branches_and_untranslated_instructions() {
        let addi = 0x3860_0001; // li r3,1
        let b = 0x4800_0008; // b +8
        let sc = 0x4400_0002; // sc
        assert_eq!(compile(0x8000_0000, &[addi, addi, b, addi], LAYOUT).unwrap().instructions, 3);
        assert_eq!(compile(0x8000_0000, &[addi, sc, addi], LAYOUT).unwrap().instructions, 1);
        assert!(compile(0x8000_0000, &[sc, addi], LAYOUT).is_none());
        let block = compile(0x8000_0000, &[addi, addi, b], LAYOUT).unwrap();
        assert_eq!(block.clocks, vec![0, 1, 2, 3]);
    }

    /// The idle loop (lwz, cmplwi, beq back), loads, stores and the common arithmetic translate.
    #[test]
    fn common_instructions_translate() {
        for word in [
            0x800d_0000u32, // lwz r0,0(r13)
            0x2800_0000,    // cmplwi r0,0
            0x4182_fff8,    // beq -8
            0x9421_fff0,    // stwu r1,-16(r1)
            0x7c08_02a6,    // mflr r0
            0x7c08_03a6,    // mtlr r0
            0x4e80_0020,    // blr
            0x5463_103a,    // rlwinm r3,r3,2,0,29
            0x7c63_2214,    // add r3,r3,r4
            0x7c63_0378,    // or r3,r3,r0 (mr)
            0x4cc1_1382,    // cror 6,1,2
            0x4c1c_0000,    // mcrf 0,7
            0x7c60_0026,    // mfcr r3
            0x7c6f_f120,    // mtcrf 255,r3
            0xbba1_fff4,    // lmw r29,-12(r1)
            0xbfa1_fff4,    // stmw r29,-12(r1)
            0x4c00_012c,    // isync
            0x7c00_00a6,    // mfmsr r0
            0x7c0c_42e6,    // mftb r0, 268
        ] {
            assert!(translated(word), "{word:#010x}");
        }
        assert!(!translated(0x7c00_0124), "mtmsr stays the interpreter's");
        assert!(!translated(0x7c00_07ac), "icbi stays the interpreter's");
        assert!(!translated(0xbbe1_fff4 & !0x001f_0000 | 0x001f_0000), "lmw r31,-12(r31) loads its base");
        assert!(ends(0x4e80_0020) && !ends(0x4cc1_1382), "blr ends a block, cror does not");
        assert!(!translated(0x8400_0000), "lwzu with rA 0 is invalid");
    }
    #[test]
    fn reg_map_allocates_most_frequent_registers() {
        let add = 0x7c63_2214; // add r3,r3,r4
        let words = [add, add, add];
        let map = RegMap::new(&words, false);
        assert_eq!(map.count, 2);
        assert_eq!(map.cached[0].0, 3);
        assert_eq!(map.cached[0].1, 7);
        assert!(map.cached[0].2); // written
        assert_eq!(map.cached[1].0, 4);
        assert_eq!(map.cached[1].1, 8);
        assert!(!map.cached[1].2); // read-only
    }

    #[test]
    fn reg_map_clean_registers_are_not_flushed() {
        let add = 0x7c63_2214; // add r3,r3,r4
        let map = RegMap::new(&[add], false);
        let mut e = Emitter::default();
        map.flush_dirty(&mut e);
        // Only r3 was written, r4 was only read.
        assert_eq!(e.code.len(), 1);
    }

    #[test]
    fn reg_map_fp_reduces_capacity() {
        let add = 0x7c63_2214; // add r3,r3,r4
        let map = RegMap::new(&[add], true); // any_floating = true
        assert_eq!(map.count, 1);
        assert_eq!(map.cached[0].0, 3);
        assert_eq!(map.cached[0].1, 8);
    }
}
