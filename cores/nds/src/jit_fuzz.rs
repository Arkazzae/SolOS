//! Differential test of the recompiler against the interpreter, on the host that can run its
//! code: random blocks of valid ARM and Thumb instructions, each run once through the
//! recompiler and once through the interpreter from the same state; registers, flags, cycles and
//! RAM must come out the same. (Instructions the translator leaves to the interpreter are in the
//! mix too, so the glue around them is exercised.)

use crate::cpu::Cpu;
use crate::hardware::{BusView, Tcm};
use crate::Nds;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        // xorshift64*.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
    fn chance(&mut self, one_in: u32) -> bool {
        self.below(one_in) == 0
    }
}

/// Where the code under test sits, and the RAM its loads and stores are meant to land in.
const CODE: u32 = 0x0200_8000;
const DATA: u32 = 0x0210_0000;
const DATA_BYTES: u32 = 0x4000;

fn cartridge() -> Vec<u8> {
    let mut rom = vec![0u8; 0x600];
    rom[..12].copy_from_slice(b"SOL NDS TEST");
    rom[12..16].copy_from_slice(b"TSTE");
    rom[16..18].copy_from_slice(b"00");
    for (at, offset, address) in [(0x20usize, 0x200u32, 0x0200_0000u32), (0x30, 0x400, 0x0380_0000)] {
        for (field, value) in [(0usize, offset), (4, address), (8, address), (12, 4)] {
            rom[at + field..at + field + 4].copy_from_slice(&value.to_le_bytes());
        }
    }
    rom
}

/// A register's value: small numbers, edges, pointers into the data area (aligned or not).
fn value(r: &mut Rng) -> u32 {
    match r.below(10) {
        0 => r.below(8),
        1 => r.next(),
        2 => 0xffff_ffff - r.below(4),
        3 => 0x8000_0000 + r.below(4) - 2,
        4 => 1u32 << r.below(32),
        5 => r.below(256),
        _ => DATA + 0x400 + r.below(DATA_BYTES - 0x800),
    }
}

fn low(r: &mut Rng) -> u32 {
    r.below(8)
}

fn any(r: &mut Rng) -> u32 {
    match r.below(20) {
        0 => 13,
        1 => 14,
        _ => r.below(13),
    }
}

fn condition(r: &mut Rng) -> u32 {
    if r.chance(6) { r.below(14) } else { 14 }
}

fn arm_data_processing(r: &mut Rng) -> u32 {
    let opcode = r.below(16);
    let compare = (8..12).contains(&opcode);
    let s = u32::from(compare || r.chance(2));
    let (rn, rd) = (any(r), if r.chance(40) { 15 } else { any(r) });
    let rd = if rd == 15 && (s == 1 || compare) { any(r) } else { rd };
    let operand = match r.below(8) {
        0..=2 => 1 << 25 | r.below(16) << 8 | r.below(256),
        3 => (if r.chance(2) { any(r) } else { r.below(16) }) | r.below(4) << 5 | r.below(32) << 7,
        4 => r.below(16) | r.below(4) << 5 | 0x10 | r.below(13) << 8, // a shift by a register
        _ => r.below(16) | r.below(3) << 5 | (1 + r.below(31)) << 7,
    };
    condition(r) << 28 | opcode << 21 | s << 20 | rn << 16 | rd << 12 | operand
}

fn arm_single(r: &mut Rng) -> u32 {
    let (p, u, b, w, l) = (r.below(2), r.below(2), r.below(2), r.below(2), r.below(2));
    let rn = low(r);
    let mut rd = any(r);
    let writeback = p == 0 || w == 1;
    if (writeback && rd == rn) || rd == 15 {
        rd = 8 + r.below(5);
    }
    let offset = if r.chance(3) {
        1 << 25 | (r.below(8) + 8) | r.below(3) << 5 | r.below(8) << 7
    } else {
        let range = if r.chance(4) { 4096 } else { 40 };
        r.below(range)
    };
    let w = if p == 0 { 0 } else { w };
    condition(r) << 28 | 0x0400_0000 | p << 24 | u << 23 | b << 22 | w << 21 | l << 20 | rn << 16 | rd << 12 | offset
}

fn arm_halfword(r: &mut Rng) -> u32 {
    let (p, u, w) = (r.below(2), r.below(2), r.below(2));
    let (sh, l) = match r.below(5) {
        0 => (1, 0), // strh
        1 => (1, 1), // ldrh
        2 => (2, 1), // ldrsb
        3 => (3, 1), // ldrsh
        _ => (1, 1),
    };
    let rn = low(r);
    let mut rd = any(r);
    let writeback = p == 0 || w == 1;
    if (writeback && rd == rn) || rd == 15 {
        rd = 8 + r.below(5);
    }
    let w = if p == 0 { 0 } else { w };
    let (immediate, high, lowbits) = if r.chance(2) {
        let off = r.below(256);
        (1, off >> 4, off & 15)
    } else {
        (0, 0, 8 + r.below(5))
    };
    condition(r) << 28
        | p << 24
        | u << 23
        | immediate << 22
        | w << 21
        | l << 20
        | rn << 16
        | rd << 12
        | high << 8
        | 0x90
        | sh << 5
        | lowbits
}

fn arm_block(r: &mut Rng) -> u32 {
    let (p, u, w, l) = (r.below(2), r.below(2), r.below(2), r.below(2));
    let rn = low(r);
    let mut list = r.below(1 << 13) & r.next() & r.next() | 1 << r.below(13);
    list &= 0x1fff;
    if l == 1 && r.chance(8) {
        list |= 1 << 15; // a load of the pc ends the block
    }
    if w == 1 && list & (1 << rn) != 0 {
        list &= !(1 << rn);
        list |= 1 << (8 + r.below(5));
    }
    let cond = if r.chance(10) { condition(r) } else { 14 };
    cond << 28 | 0x0800_0000 | p << 24 | u << 23 | w << 21 | l << 20 | rn << 16 | list
}

/// The status register idioms: mrs rd, cpsr alone, or mrs, orr or bic of the interrupt and fast
/// interrupt bits, msr cpsr_c (a register holding a random mode would be undefined behaviour).
fn arm_status(r: &mut Rng) -> Vec<u32> {
    let rd = r.below(13);
    if r.chance(5) {
        // The flags from a register or an immediate, the SPSR read (system mode has none: it reads the CPSR).
        return match r.below(3) {
            0 => vec![0xe128_f000 | rd],                                   // msr cpsr_f, rd
            1 => vec![0xe328_f000 | r.below(16) << 8 | r.below(256)],        // msr cpsr_f, #imm
            _ => vec![0xe14f_0000 | rd << 12],                              // mrs rd, spsr
        };
    }
    let mrs = 0xe10f_0000 | rd << 12;
    if r.chance(3) {
        return vec![mrs];
    }
    if r.chance(6) {
        // A switch of mode (to supervisor or back to system), banked registers and all.
        let mode = [0x13, 0x1f, 0x12][r.below(3) as usize];
        let clear = 0xe3c0_0000 | rd << 16 | rd << 12 | 0x1f; // bic rd, rd, #0x1f
        let set = 0xe380_0000 | rd << 16 | rd << 12 | mode; // orr rd, rd, #mode
        return vec![mrs, clear, set, 0xe121_f000 | rd];
    }
    let bits = [0x80, 0x40, 0xc0][r.below(3) as usize];
    let op = if r.chance(2) { 0xe380_0000 } else { 0xe3c0_0000 }; // orr or bic
    let modify = op | rd << 16 | rd << 12 | bits;
    let msr = 0xe121_f000 | rd;
    vec![mrs, modify, msr]
}

/// MCR p15 of the cache and TLB maintenance kind (not the ones that halt the CPU).
fn arm_maintenance(r: &mut Rng) -> u32 {
    loop {
        let (crn, crm, opc2) = (7 + r.below(2), r.below(16), r.below(8));
        if crn == 7 && matches!((crm, opc2), (0, 4) | (8, 2)) {
            continue;
        }
        return condition(r) << 28 | 0x0e00_0f10 | crn << 16 | any(r) << 12 | opc2 << 5 | crm;
    }
}

fn arm_instruction(r: &mut Rng) -> u32 {
    match r.below(21) {
        20 => arm_maintenance(r),
        0..=9 => arm_data_processing(r),
        10..=12 => arm_single(r),
        13 | 14 => arm_halfword(r),
        15 | 16 => arm_block(r),
        // mul, mla and their flag-setting forms
        17 => 0xe000_0090 | r.below(4) << 20 | any(r) | any(r) << 8 | any(r) << 12 | any(r) << 16,
        18 => 0xe16f_0f10 | r.below(13) << 12 | r.below(16), // clz
        _ => condition(r) << 28 | 0x0a00_0000 | r.below(8), // a short forward branch
    }
}

fn thumb_instruction(r: &mut Rng) -> u16 {
    let (a, b, c) = (low(r), low(r), low(r));
    let h = match r.below(20) {
        0 | 1 => r.below(3) << 11 | r.below(32) << 6 | a << 3 | b, // shifts by an immediate
        2 => 0x1800 | r.below(4) << 9 | c << 6 | a << 3 | b,      // add/sub
        3 | 4 => 0x2000 | r.below(4) << 11 | a << 8 | r.below(256), // mov/cmp/add/sub imm8
        5 | 6 => 0x4000 | r.below(16) << 6 | a << 3 | b,             // alu
        7 => {
            let (rs, rd) = (any(r), if r.chance(30) { 15 } else { any(r) });
            0x4400 | r.below(3) << 8 | (rd & 8) << 4 | (rs & 8) << 3 | (rs & 7) << 3 | (rd & 7)
        }
        8 => 0x4800 | a << 8 | r.below(4),                          // ldr rd, [pc, #imm]
        9 | 10 => 0x5000 | r.below(8) << 9 | c << 6 | a << 3 | b,   // load/store register offset
        11 | 12 => (0x6000 + r.below(6) * 0x800) | r.below(32) << 6 | a << 3 | b,
        13 => 0x9000 | r.below(2) << 11 | a << 8 | r.below(8),       // sp-relative
        14 => 0xa000 | r.below(2) << 11 | a << 8 | r.below(16),      // add rd, pc|sp, #imm
        15 => 0xb000 | r.below(2) << 7 | r.below(16),                // add sp, #imm
        16 => 0xb400 | r.below(2) << 11 | r.below(2) << 8 | r.below(256), // push/pop
        17 => 0xc000 | r.below(2) << 11 | a << 8 | (r.below(256) & r.next() & 0xff | 1 << r.below(8)),
        _ => 0xd000 | r.below(14) << 8 | r.below(8),                  // a short conditional branch
    };
    let mut h = h as u16;
    // Thumb ldmia/stmia with the base in the list is unpredictable.
    if h >> 12 == 0xc {
        let rb = (h >> 8 & 7) as u16;
        if h & (1 << rb) != 0 {
            h &= !(1 << rb);
            h |= 1 << ((rb + 1) & 7);
        }
        if h & 0xff == 0 {
            h |= 1 << ((rb + 2) & 7);
        }
    }
    // A pop {pc} (or an empty list) is fine, and so is a push; nothing to fix.
    h
}

/// Cpu state compared as text: every register, the flags and the saved states.
fn state(cpu: &Cpu) -> String {
    format!("{cpu:?}")
}

struct Case {
    thumb: bool,
    arm9: bool,
    seed: u64,
}

/// The instructions of a case (their number is the case's own), then the same case cut to its
/// first `keep` instructions.
fn run_case(case: &Case, keep: Option<u32>) -> Result<u32, String> {
    let mut r = Rng(case.seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..4 {
        r.next();
    }
    let mut base = Nds::new(&cartridge()).map_err(|e| format!("{e:?}"))?;
    let core = usize::from(!case.arm9);
    // The block: a handful of random instructions, then a branch away.
    let count = 1 + r.below(14);
    let mut instructions: Vec<u32> = Vec::new();
    for _ in 0..count {
        if case.thumb {
            instructions.push(u32::from(thumb_instruction(&mut r)));
        } else if r.chance(24) {
            instructions.extend(arm_status(&mut r));
        } else {
            instructions.push(arm_instruction(&mut r));
        }
    }
    let count = instructions.len() as u32;
    let used = keep.map_or(count, |k| k.min(count)) as usize;
    // (FUZZ_SKIP drops that many instructions from the front, to narrow a failure down.)
    let skip: usize = std::env::var("FUZZ_SKIP").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let instructions = &instructions[skip.min(used)..];
    let used = used - skip.min(used);
    let mut code = Vec::new();
    if case.thumb {
        for &h in &instructions[..used] {
            code.extend_from_slice(&(h as u16).to_le_bytes());
        }
        code.extend_from_slice(&0xe7ffu16.to_le_bytes());
        code.extend_from_slice(&0u16.to_le_bytes());
    } else {
        for &w in &instructions[..used] {
            code.extend_from_slice(&w.to_le_bytes());
        }
        code.extend_from_slice(&0xea00_0010u32.to_le_bytes());
    }
    if std::env::var_os("FUZZ_SHOW").is_some() {
        let words: Vec<String> = instructions[..used].iter().map(|w| format!("{w:x}")).collect();
        eprintln!("seed {} {} {}: {}", case.seed, if case.thumb { "thumb" } else { "arm" }, if case.arm9 { "arm9" } else { "arm7" }, words.join(" "));
    }
    for (i, b) in code.iter().enumerate() {
        base.hw.main[(CODE as usize & 0x3fffff) + i] = *b;
    }
    for i in 0..DATA_BYTES as usize {
        base.hw.main[(DATA as usize & 0x3fffff) + i] = r.next() as u8;
    }
    let cpu = &mut base.cpus[core];
    for n in 0..13 {
        cpu.r[n] = value(&mut r);
    }
    cpu.r[13] = DATA + 0x2000 + r.below(0x400) * 4;
    cpu.r[14] = value(&mut r);
    cpu.r[15] = CODE;
    cpu.cpsr = (r.below(16) << 28) | 0x1f | if case.thumb { 0x20 } else { 0 };
    // Everything out of the way of the block's own code and its data.
    base.hw.after_load();
    let before = base.cpus[core].clone();
    let mut jitted = base.clone();
    let mut stepped = base;
    jitted.enable_jit(true);

    let tcm = Tcm::from_cpu(&jitted.cpus[0]);
    let cycles = {
        let mut bus = BusView { hw: &mut jitted.hw, core, tcm };
        let (cpu, jit) = (&mut jitted.cpus[core], &mut jitted.jit);
        match jit.run(case.arm9, cpu, &mut bus, 1 << 20, 0) {
            Some(cycles) => cycles,
            None => return Ok(count), // the first instruction is the interpreter's
        }
    };
    // The interpreter takes the same instructions: until it has spent the same cycles.
    let mut spent = 0;
    let mut steps = 0;
    {
        let tcm = Tcm::from_cpu(&stepped.cpus[0]);
        let mut bus = BusView { hw: &mut stepped.hw, core, tcm };
        while spent < cycles && steps < 64 {
            let step = stepped.cpus[core].step(&mut bus);
            spent += step.cycles.max(1);
            steps += 1;
            if step.trap.is_some() {
                return Ok(count);
            }
        }
    }
    let describe = |what: &str| {
        let words: Vec<String> = if case.thumb {
            code.chunks(2).map(|c| format!("{:04x}", u16::from_le_bytes([c[0], c[1]]))).collect()
        } else {
            code.chunks(4).map(|c| format!("{:08x}", u32::from_le_bytes([c[0], c[1], c[2], c[3]]))).collect()
        };
        format!(
            "{what}\n  seed {}, {} on the {}, {} instructions: {}\n  before: r {:x?} cpsr {:08x}",
            case.seed,
            if case.thumb { "Thumb" } else { "ARM" },
            if case.arm9 { "ARM9" } else { "ARM7" },
            used,
            words.join(" "),
            before.r,
            before.cpsr
        )
    };
    if spent != cycles {
        return Err(describe(&format!("cycles: recompiled {cycles}, interpreted {spent} in {steps} steps")));
    }
    jitted.cpus[core].fast = [0; 2];
    let (a, b) = (&jitted.cpus[core], &stepped.cpus[core]);
    let mut diffs = Vec::new();
    for n in 0..16 {
        if a.r[n] != b.r[n] {
            diffs.push(format!("r{n}: recompiled {:08x}, interpreted {:08x}", a.r[n], b.r[n]));
        }
    }
    if a.cpsr != b.cpsr {
        diffs.push(format!("cpsr: recompiled {:08x}, interpreted {:08x}", a.cpsr, b.cpsr));
    }
    if diffs.is_empty() && state(a) != state(b) {
        diffs.push("some other part of the CPU state differs".to_string());
    }
    if !diffs.is_empty() {
        return Err(describe(&format!("registers differ: {}", diffs.join("; "))));
    }
    if jitted.hw.main != stepped.hw.main {
        let at = jitted.hw.main.iter().zip(&stepped.hw.main).position(|(x, y)| x != y).unwrap_or(0);
        return Err(describe(&format!(
            "RAM differs at {:08x}: recompiled {:02x}, interpreted {:02x}",
            0x0200_0000 + at,
            jitted.hw.main[at],
            stepped.hw.main[at]
        )));
    }
    Ok(count)
}

fn fuzz(thumb: bool, arm9: bool, cases: u64) {
    let mut failures = Vec::new();
    let log = std::env::var_os("FUZZ_LOG").is_some();
    let first = std::env::var("FUZZ_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(1);
    let last = std::env::var("FUZZ_TO").ok().and_then(|v| v.parse().ok()).unwrap_or(cases);
    for seed in first..=last {
        if log {
            eprintln!("seed {seed}");
        }
        let case = Case { thumb, arm9, seed };
        let keep: Option<u32> = std::env::var("FUZZ_KEEP").ok().and_then(|v| v.parse().ok());
        if run_case(&case, keep).is_err() {
            // The shortest start of the block that already differs.
            let message = (1..=14)
                .find_map(|keep| run_case(&case, Some(keep)).err())
                .unwrap_or_else(|| "differs only as a whole".to_string());
            failures.push(message);
            if failures.len() >= 6 {
                break;
            }
        }
    }
    assert!(failures.is_empty(), "{} failures, the first:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn recompiled_arm_blocks_match_the_interpreter_on_the_arm9() {
    fuzz(false, true, 4000);
}

#[test]
fn recompiled_thumb_blocks_match_the_interpreter_on_the_arm9() {
    fuzz(true, true, 4000);
}

#[test]
fn recompiled_arm_blocks_match_the_interpreter_on_the_arm7() {
    fuzz(false, false, 3000);
}

#[test]
fn recompiled_thumb_blocks_match_the_interpreter_on_the_arm7() {
    fuzz(true, false, 3000);
}

/// Programs of several blocks that jump to one another, run once through the recompiler (every
/// block translated beforehand, so its exits chain into the next block by themselves) and once
/// through the interpreter.
fn run_chain_case(seed: u64, arm9: bool) -> Result<(), String> {
    let mut r = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    for _ in 0..4 {
        r.next();
    }
    let core = usize::from(!arm9);
    let mut base = Nds::new(&cartridge()).map_err(|e| format!("{e:?}"))?;
    let blocks = 3 + r.below(4);
    let mut program: Vec<u32> = vec![0; 64 * blocks as usize + 16];
    for k in 0..blocks {
        let mut words = Vec::new();
        for _ in 0..1 + r.below(8) {
            if r.chance(24) {
                words.extend(arm_status(&mut r));
            } else {
                words.push(arm_instruction(&mut r));
            }
        }
        // Now and then a loop that stores, a few trips of it (the chain may go round it).
        if r.chance(4) {
            let body = words.len() as u32;
            words.insert(0, 0xe3a0_c000 | (2 + r.below(3))); // mov r12, #trips
            words.push(0xe581_0000 | (r.below(8) * 4)); // str r0, [r1, #n]
            words.push(0xe25c_c001); // subs r12, r12, #1
            let here = 64 * k + words.len() as u32;
            words.push(0x1a00_0000 | (((64 * k + 1) as i32 - (here as i32 + 2)) as u32 & 0xff_ffff)); // bne body
            let _ = body;
        }
        // How the block goes on: a branch, an add to the pc, or a bx through r12 (the last block
        // goes to untranslated code, where the chain ends).
        let here = 64 * k + words.len() as u32;
        let next = if k + 1 == blocks { 64 * blocks + 8 } else { 64 * (k + 1) };
        let offset = |from: u32| (next - (from + 2)) * 4; // bytes from where the pc reads
        match r.below(4) {
            0 | 1 => words.push(0xea00_0000 | (next - (here + 2))),
            2 => words.push(0xe28f_f000 | offset(here)),
            _ => {
                words.push(0xe28f_c000 | offset(here));
                words.push(0xe12f_ff1c); // bx r12
            }
        }
        let at = 64 * k as usize;
        program[at..at + words.len()].copy_from_slice(&words);
    }
    for (i, w) in program.iter().enumerate() {
        base.hw.main[(CODE as usize & 0x3fffff) + 4 * i..][..4].copy_from_slice(&w.to_le_bytes());
    }
    for i in 0..DATA_BYTES as usize {
        base.hw.main[(DATA as usize & 0x3fffff) + i] = r.next() as u8;
    }
    let cpu = &mut base.cpus[core];
    for n in 0..13 {
        cpu.r[n] = value(&mut r);
    }
    cpu.r[13] = DATA + 0x2000 + r.below(0x400) * 4;
    cpu.r[14] = value(&mut r);
    cpu.r[15] = CODE;
    cpu.cpsr = (r.below(16) << 28) | 0x1f;
    base.hw.after_load();
    let before = base.cpus[core].clone();
    let mut jitted = base.clone();
    let mut stepped = base;
    jitted.enable_jit(true);
    let tcm = Tcm::from_cpu(&jitted.cpus[0]);
    // Translate every block first, so the exits chain.
    for k in 0..blocks {
        let mut bus = BusView { hw: &mut jitted.hw, core, tcm };
        jitted.jit.prepare(arm9, CODE + 256 * k, &mut bus);
    }
    let cycles = {
        let mut bus = BusView { hw: &mut jitted.hw, core, tcm };
        let (cpu, jit) = (&mut jitted.cpus[core], &mut jitted.jit);
        match jit.run(arm9, cpu, &mut bus, 1 << 20, 3000) {
            Some(cycles) => cycles,
            None => return Ok(()),
        }
    };
    let mut spent = 0;
    let mut steps = 0;
    {
        let tcm = Tcm::from_cpu(&stepped.cpus[0]);
        let mut bus = BusView { hw: &mut stepped.hw, core, tcm };
        while spent < cycles && steps < 8192 {
            let step = stepped.cpus[core].step(&mut bus);
            spent += step.cycles.max(1);
            steps += 1;
            if step.trap.is_some() {
                return Ok(());
            }
        }
    }
    let describe = |what: String| {
        let words: Vec<String> = program.iter().take(64 * blocks as usize).map(|w| format!("{w:08x}")).collect();
        format!("{what}\n  seed {seed}, {} blocks on the {}: {}\n  before: r {:x?} cpsr {:08x}", blocks, if arm9 { "ARM9" } else { "ARM7" }, words.join(" "), before.r, before.cpsr)
    };
    if spent != cycles {
        return Err(describe(format!("cycles: recompiled {cycles}, interpreted {spent} in {steps} steps")));
    }
    jitted.cpus[core].fast = [0; 2];
    let (a, b) = (&jitted.cpus[core], &stepped.cpus[core]);
    let mut diffs = Vec::new();
    for n in 0..16 {
        if a.r[n] != b.r[n] {
            diffs.push(format!("r{n}: recompiled {:08x}, interpreted {:08x}", a.r[n], b.r[n]));
        }
    }
    if a.cpsr != b.cpsr {
        diffs.push(format!("cpsr: recompiled {:08x}, interpreted {:08x}", a.cpsr, b.cpsr));
    }
    if !diffs.is_empty() {
        return Err(describe(format!("registers differ: {}", diffs.join("; "))));
    }
    if jitted.hw.main != stepped.hw.main {
        let at = jitted.hw.main.iter().zip(&stepped.hw.main).position(|(x, y)| x != y).unwrap_or(0);
        return Err(describe(format!("RAM differs at {:08x}", 0x0200_0000 + at)));
    }
    Ok(())
}

fn fuzz_chains(arm9: bool, cases: u64) {
    let from: u64 = std::env::var("FUZZ_FROM").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
    let to: u64 = std::env::var("FUZZ_TO").ok().and_then(|v| v.parse().ok()).unwrap_or(cases);
    let mut failures = Vec::new();
    for seed in from..to {
        if let Err(message) = run_chain_case(seed, arm9) {
            failures.push(message);
            if failures.len() >= 4 {
                break;
            }
        }
    }
    assert!(failures.is_empty(), "{} failures, the first:\n{}", failures.len(), failures.join("\n"));
}

#[test]
fn chained_blocks_match_the_interpreter_on_the_arm9() {
    fuzz_chains(true, 1500);
}

#[test]
fn chained_blocks_match_the_interpreter_on_the_arm7() {
    fuzz_chains(false, 1500);
}
