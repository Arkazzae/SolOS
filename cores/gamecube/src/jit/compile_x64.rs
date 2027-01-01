//! System V x86-64 Gekko block compiler. RBP points to Cpu, R12 to Fpu,
//! R13 to RAM and R14 to State. EBX holds the remaining instruction budget
//! and R15D counts clocks since the last catch-up. All six survive Rust calls.
//! Offsets inside a Compiled block are bytes on x86.
use super::{shared::*, x64_float, x64_integer, x64_memory};
use std::mem::offset_of;

#[derive(Default)]
pub(super) struct Asm(Vec<u8>);

impl Asm {
    pub fn pos(&self) -> usize {
        self.0.len()
    }
    pub fn emit(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
    }
    pub fn u32(&mut self, v: u32) {
        self.emit(&v.to_le_bytes());
    }
    pub fn imm64(&mut self, v: u64) {
        self.emit(&v.to_le_bytes());
    }
    fn hole(&mut self) -> usize {
        let p = self.pos();
        self.u32(0);
        p
    }
    pub fn jcc(&mut self, cc: u8) -> usize {
        self.emit(&[0x0f, 0x80 | cc]);
        self.hole()
    }
    pub fn jmp(&mut self) -> usize {
        self.emit(&[0xe9]);
        self.hole()
    }
    fn patch(&mut self, p: usize, to: usize) {
        self.0[p..p + 4].copy_from_slice(&((to as i32) - (p as i32 + 4)).to_le_bytes());
    }
    pub fn bind(&mut self, p: usize) {
        self.patch(p, self.pos());
    }
    fn back(&mut self, to: usize) {
        let p = self.jmp();
        self.patch(p, to);
    }
    fn cpu(&mut self, op: u8, reg: u8, off: i32) {
        if reg >= 8 {
            self.emit(&[0x44]);
        }
        let m = (reg & 7) << 3;
        if let Ok(b) = i8::try_from(off) {
            self.emit(&[op, 0x45 | m, b as u8]);
        } else {
            self.emit(&[op, 0x85 | m]);
            self.u32(off as u32);
        }
    }
    pub fn load(&mut self, reg: u8, off: i32) {
        self.cpu(0x8b, reg, off);
    }
    pub fn store(&mut self, reg: u8, off: i32) {
        self.cpu(0x89, reg, off);
    }
    fn set(&mut self, off: i32, val: u32) {
        self.cpu(0xc7, 0, off);
        self.u32(val);
    }
    fn leave(&mut self, reason: u32) {
        self.emit(&[0xb8]);
        self.u32(reason);
        self.emit(&[0x41, 0xff, 0x66, offset_of!(State, leave) as u8]);
    }
    fn align(&mut self, n: usize) {
        while self.pos() % n != 0 {
            self.emit(&[0x90]);
        }
    }
    fn finish(mut self) -> Vec<u32> {
        self.align(4);
        self.0
            .chunks_exact(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect()
    }
    fn charge(&mut self, count: usize, clocks: u32) {
        if count != 0 {
            self.emit(&[0x83, 0xeb, count as u8]); // sub ebx,count
            if clocks < 128 {
                self.emit(&[0x41, 0x83, 0xc7, clocks as u8]);
            } else {
                self.emit(&[0x41, 0x81, 0xc7]);
                self.u32(clocks);
            }
        }
    }
    fn call(&mut self, target: usize, w: u32, pc: u32) {
        self.emit(&[0x49, 0x8b, 0x7e, offset_of!(State, machine) as u8, 0xbe]);
        self.u32(w);
        self.emit(&[0xba]);
        self.u32(pc);
        self.emit(&[0x48, 0xb8]);
        self.imm64(target as u64);
        self.emit(&[0xff, 0xd0, 0x85, 0xc0]); // call rax; test eax,eax
    }
}

pub fn trampoline(at: usize) -> (Vec<u32>, usize) {
    let mut a = Asm::default();
    a.emit(&[0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, 0x50]); // saved registers + alignment
    a.emit(&[0x48, 0x89, 0xfd, 0x49, 0x89, 0xf5, 0x49, 0x89, 0xd4, 0x49, 0x89, 0xce]);
    a.emit(&[0x8b, 0x59, offset_of!(State, budget) as u8, 0x44, 0x8b, 0x39]);
    a.emit(&[0xff, 0x61, offset_of!(State, target) as u8]);
    let leave = at + a.pos();
    a.emit(&[0x45, 0x89, 0x3e, 0x41, 0x8b, 0x4e, offset_of!(State, budget) as u8]);
    a.emit(&[
        0x29,
        0xd9,
        0x41,
        0x89,
        0x4e,
        offset_of!(State, ran) as u8,
        0x41,
        0x89,
        0x5e,
        offset_of!(State, budget) as u8,
    ]);
    a.emit(&[0x59, 0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, 0xc3]);
    (a.finish(), leave)
}

pub fn reaches(from: usize, to: usize) -> bool {
    from.abs_diff(to) < i32::MAX as usize
}
pub fn link_site(slot: usize, to: usize) -> Option<usize> {
    reaches(slot, to).then_some(slot)
}
pub fn retarget(_: u32, slot: usize, to: usize) -> u32 {
    to.wrapping_sub(slot + 4) as u32
}

/// All incoming links to an obsolete block now jump to the replacement.
///
/// # Safety
/// Both pointers must reference live blocks of this cache and no code may
/// run in it while its entry point is being changed.
pub(super) unsafe fn redirect(old: *const u32, new: *const u32) {
    let p = old.cast_mut().cast::<u8>();
    // Safety: the owner is outside the translated code and both blocks are
    // in the same live code cache. Every entry has at least five bytes.
    unsafe {
        p.write(0xe9);
        p.add(1)
            .cast::<u32>()
            .write_unaligned(retarget(0, p as usize + 1, new as usize));
    }
}

// A fixed PC goes through a linkable jump. LR and CTR use the same physical
// address cache as run_blocks, after checking the cached RAM mapping.
fn dispatch(a: &mut Asm, target: Option<u32>, branch: bool, fast: bool, interrupts: bool) {
    let due = if interrupts {
        // ECX holds the MSR bits that changed and EAX the new MSR.
        a.emit(&[0x85, 0xc1]);
        Some(a.jcc(5))
    } else if branch {
        a.emit(&[0x41, 0x83, 0xff, crate::SLICE as u8]);
        Some(a.jcc(3))
    } else {
        None
    };
    let jump = a.pos();
    if let Some(pc) = target {
        if fast {
            while a.pos() % 4 != 3 {
                a.emit(&[0x90]);
            }
            let slot = a.jmp();
            a.emit(&[0x48, 0x8d, 0x05]); // lea rax,[rip+slot]
            let rel = a.hole();
            a.patch(rel, slot);
            a.emit(&[0x49, 0x89, 0x46, offset_of!(State, slot) as u8]);
        }
        a.set(CPU_PC, pc);
    } else {
        // EDX is the guest target, the slot index in bytes is (physical & 0xfffc)*4.
        if fast {
            a.emit(&[0x8d, 0x82]);
            a.u32(0x80000000);
            a.emit(&[0x3d]);
            a.u32(RAM_SIZE);
            let outside = a.jcc(3);
            a.emit(&[0x0f, 0xb7, 0xc8, 0x49, 0x8b, 0x76, offset_of!(State, block_cache) as u8]);
            a.emit(&[0x39, 0x04, 0x8e]); // cmp [rsi+rcx*4],eax
            let miss = a.jcc(5);
            a.emit(&[0x48, 0x8b, 0x44, 0x8e, 8, 0x48, 0x85, 0xc0]);
            let empty = a.jcc(4);
            a.emit(&[0xff, 0xe0]);
            a.bind(outside);
            a.bind(miss);
            a.bind(empty);
        }
        a.store(2, CPU_PC);
    }
    a.leave(NEXT);
    if let Some(due) = due {
        a.bind(due);
        // As in the ARM backend, delay ticks only while no event can be due.
        a.emit(&[0x41, 0x81, 0xff]);
        a.u32(crate::QUIET_TICK);
        let large = a.jcc(7);
        a.emit(&[0x41, 0x83, 0x7e, offset_of!(State, ticks_left) as u8, 0]);
        let out = a.jcc(4);
        a.emit(&[0x41, 0xff, 0x4e, offset_of!(State, ticks_left) as u8]);
        a.emit(&[0x45, 0x01, 0x7e, offset_of!(State, pending) as u8, 0x45, 0x31, 0xff]);
        a.back(jump);
        a.bind(large);
        a.bind(out);
        if let Some(pc) = target {
            a.set(CPU_PC, pc);
        } else {
            a.store(2, CPU_PC);
        }
        a.leave(CAUGHT_UP_BOUNDARY);
    }
}

fn branch(a: &mut Asm, pc: u32, w: u32, fast: bool, idle: bool, body: usize) {
    let op = w >> 26;
    let bo = (w >> 21) & 31;
    let fall = pc + 4;
    if op == 19 {
        a.load(2, if xo(w) == 16 { CPU_LR } else { CPU_CTR });
        a.emit(&[0x83, 0xe2, 0xfc]);
    }
    if w & 1 != 0 {
        a.set(CPU_LR, fall);
    }
    let mut skipped = Vec::new();
    if op != 18 {
        if bo & 4 == 0 {
            a.cpu(0xff, 1, CPU_CTR); // dec
            skipped.push(a.jcc(if bo & 2 == 0 { 4 } else { 5 }));
        }
        if bo & 16 == 0 {
            a.cpu(0xf7, 0, CPU_CR);
            a.u32(0x80000000 >> ((w >> 16) & 31));
            skipped.push(a.jcc(if bo & 8 != 0 { 4 } else { 5 }));
        }
    }
    let target = if op == 19 {
        None
    } else {
        let disp = if op == 18 {
            ((w << 6) as i32 >> 6) as u32
        } else {
            w as i16 as i32 as u32
        };
        Some((if w & 2 == 0 { pc } else { 0u32 }).wrapping_add(disp & !3))
    };
    if idle {
        // The verifier runs this entire wait up to the device deadline.
        a.emit(&[0x41, 0x83, 0xff, crate::SLICE as u8]);
        let again = a.jcc(2);
        a.patch(again, body);
    }
    dispatch(a, target, true, fast, false);
    if !skipped.is_empty() {
        for p in skipped {
            a.bind(p);
        }
        dispatch(a, Some(fall), true, fast, false);
    }
}

fn check_source(a: &mut Asm, pc: u32, words: &[u32], middle: bool) {
    let mut stale = Vec::new();
    for (i, &w) in words.iter().enumerate() {
        a.emit(&[0x41, 0x81, 0xbd]);
        a.u32(pc - 0x80000000 + i as u32 * 4);
        a.u32(w.swap_bytes());
        stale.push(a.jcc(5));
    }
    let same = a.jmp();
    for p in stale {
        a.bind(p);
    }
    if !middle {
        a.set(CPU_PC, pc);
    }
    a.leave(STALE);
    a.bind(same);
}

pub fn compile(pc: u32, words: &[u32], layout: Layout) -> Option<Compiled> {
    let mut count = 0;
    for &w in words.iter().take(MAX_INSTRUCTIONS) {
        if !translated(w) {
            break;
        }
        count += 1;
        if ends(w) {
            break;
        }
    }
    if count == 0 {
        return None;
    }
    let words = &words[..count];
    let fp = words.iter().any(|&w| floating(w));
    let idle = !layout.fast_devices && idle_loop(words);
    let mut flags = vec![false; count];
    let mut live = true;
    if layout.sticky_inexact {
        for (i, &w) in words.iter().enumerate().rev() {
            match float_operation(w) {
                Some(FloatOperation::Arithmetic { .. }) => {
                    flags[i] = !live;
                    live = false;
                }
                Some(FloatOperation::Compare { .. }) => live = true,
                None if floating(w) && float_access(w).is_none() => live = true,
                _ => {}
            }
        }
    }
    let flags_dead = flags.contains(&true);
    let mut a = Asm::default();
    let guard = |a: &mut Asm, mid: bool| {
        let mut bad = Vec::new();
        let needed = if idle { crate::SLICE + 3 } else { count as u32 };
        if mid {
            a.emit(&[0xb8]);
            a.u32(needed);
            a.emit(&[0x41, 0x2b, 0x46, offset_of!(State, skipped) as u8, 0x39, 0xc3]);
        } else {
            a.emit(&[0x83, 0xfb, needed as u8]);
        }
        bad.push(a.jcc(2));
        if fp {
            a.cpu(0xf7, 0, CPU_MSR);
            a.u32(MSR_FP);
            bad.push(a.jcc(4));
        }
        if flags_dead {
            a.emit(&[0x41, 0xf7, 0x84, 0x24]);
            a.u32(FPSCR as u32);
            a.u32(XX);
            bad.push(a.jcc(4));
        }
        bad
    };
    let bad = guard(&mut a, false);
    // Compare the source after the guest invalidates its instruction cache.
    a.load(0, CPU_CODE_EPOCH);
    a.emit(&[0x3b, 0x05]);
    let epoch_read = a.hole();
    let recheck = a.jcc(5);
    let body = a.pos();
    let mut bodies = Vec::new();
    let mut clocks = vec![0];
    let mut slow = Vec::new();
    for (i, &w) in words.iter().enumerate() {
        bodies.push(a.pos() as u32);
        clocks.push(clocks[i] + crate::clocks(w));
        let mut exits = Vec::new();
        if ends(w) {
            if w >> 26 == 31 {
                // mtmsr: only changing the external interrupt enable bit is safe.
                a.load(0, gpr((w >> 21) & 31));
                a.load(1, CPU_MSR);
                a.emit(&[0x31, 0xc1, 0xf7, 0xc1]); // xor ecx,eax; test ecx,!EE
                a.u32(!crate::cpu::MSR_EE);
                slow.push((i, vec![a.jcc(5)], a.pos()));
                a.store(0, CPU_MSR);
            }
            break;
        }
        let emitted = if access(w).is_some() || matches!(w >> 26, 46 | 47) || float_access(w).is_some() {
            x64_memory::memory(&mut a, w, &layout, &mut exits)
        } else if floating(w) {
            x64_float::float(&mut a, w, &layout, &mut exits, flags[i])
        } else {
            x64_integer::integer(&mut a, w)
        };
        if !emitted {
            exits.push(a.jmp());
        }
        if !exits.is_empty() {
            slow.push((i, exits, a.pos()));
        }
    }
    a.charge(count, clocks[count]);
    let last = words[count - 1];
    if crate::is_branch(last) {
        branch(
            &mut a,
            pc + 4 * (count - 1) as u32,
            last,
            layout.fast_devices,
            idle,
            body,
        );
    } else {
        dispatch(
            &mut a,
            Some(pc + 4 * count as u32),
            false,
            layout.fast_devices,
            ends(last),
        );
    }
    for p in bad {
        a.bind(p);
    }
    a.set(CPU_PC, pc);
    a.leave(NOT_ENTERED);
    for (i, exits, back) in slow {
        for p in exits {
            a.bind(p);
        }
        let w = words[i];
        let address = pc + i as u32 * 4;
        if floating(w) || (layout.fast_devices && access(w).is_some()) {
            let helper = if floating(w) { layout.helper } else { layout.interpret };
            a.call(helper, w, address);
            let ok = a.jcc(4);
            a.patch(ok, back);
        }
        a.charge(i, clocks[i]);
        a.set(CPU_PC, address);
        a.leave(LEFT);
    }
    a.bind(recheck);
    check_source(&mut a, pc, words, false);
    a.emit(&[0x89, 0x05]);
    let epoch_write = a.hole();
    a.back(body);
    a.align(4);
    a.bind(epoch_read);
    a.bind(epoch_write);
    a.u32(layout.code_epoch);

    // Re-enter at a later instruction after a single interpreted access.
    // Discount its prefix from the clocks and budget charged by the epilogue.
    let resume = a.pos() as u32;
    let bad = guard(&mut a, true);
    check_source(&mut a, pc, words, true);
    a.emit(&[0x41, 0x03, 0x5e, offset_of!(State, skipped) as u8]);
    a.emit(&[0x45, 0x2b, 0x7e, offset_of!(State, skipped_clocks) as u8]);
    a.emit(&[0x41, 0xff, 0x66, offset_of!(State, resume) as u8]);
    for p in bad {
        a.bind(p);
    }
    a.leave(NOT_ENTERED);
    Some(Compiled {
        code: a.finish(),
        instructions: count,
        clocks,
        bodies,
        resume,
        flags_dead,
    })
}

#[cfg(test)]
mod tests {
    use crate::{GameCube, cpu::MSR_EE};

    const PC: u32 = 0x8000_4000;

    fn program(words: &[u32]) -> GameCube {
        let mut machine = GameCube::new();
        machine.cpu_mut().pc = PC;
        for (i, &word) in words.iter().enumerate() {
            machine.memory_mut().write_u32(PC + i as u32 * 4, word).unwrap();
        }
        machine.jit.enabled = true;
        machine
    }

    #[test]
    fn linked_loop_rechecks_modified_target_and_can_switch_to_verification() {
        if !crate::jit::supported() {
            return;
        }
        // b +8; nop; addi r3,r3,1; b -12
        let mut gc = program(&[0x4800_0008, 0x6000_0000, 0x3863_0001, 0x4bff_fff4]);
        assert_eq!(gc.run(300).executed, 300);
        assert!(gc.jit.stats.links >= 2);
        assert_eq!(gc.cpu().gpr[3], 100);
        gc.memory_mut().write_u32(PC + 8, 0x3863_0002).unwrap();
        gc.cpu_mut().code_epoch.set(1);
        assert_eq!(gc.run(300).executed, 300);
        assert_eq!(gc.cpu().gpr[3], 300);
        assert_eq!(gc.jit.stats.source_changes, 1);
        gc.jit.verify = true;
        assert_eq!(gc.run(300).executed, 300);
        assert_eq!(gc.cpu().gpr[3], 500);
    }

    #[test]
    fn indirect_branches_and_interrupt_enable_obey_short_budgets() {
        if !crate::jit::supported() {
            return;
        }
        // mtmsr r3; addi r4,r4,1; bl +8; b -12; mtmsr r5; blr
        let mut gc = program(&[
            0x7c60_0124,
            0x3884_0001,
            0x4800_0009,
            0x4bff_fff4,
            0x7ca0_0124,
            0x4e80_0020,
        ]);
        gc.cpu_mut().gpr[3] = MSR_EE;
        gc.cpu_mut().spr[crate::cpu::SPR_DEC] = 100_000;
        let mut reference = gc.clone();
        reference.jit.enabled = false;
        for budget in [2, 1, 7, 30, 133, 4000, 1, 1, 1, 65, 129] {
            let report = gc.run(budget);
            assert_eq!(report.executed, budget);
            assert_eq!(report, reference.run(budget));
            assert_eq!(gc.cpu(), reference.cpu());
            assert_eq!(gc.lag, reference.lag);
            assert_eq!(gc.instructions(), reference.instructions());
        }
        assert!(gc.jit.stats.instructions > 4000);
    }
}
