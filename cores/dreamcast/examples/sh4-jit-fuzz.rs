//! Differential test of the SH-4 recompiler: random programs run by the interpreter alone and by the interpreter with
//! the recompiler, and the registers and the memory they touch compared. Only a 64-bit ARM host runs the recompiler
//! (elsewhere it says so and only checks that the translator takes every program).
//!
//!     cargo run --release -p dreamcast --example sh4-jit-fuzz -- [programs] [seed]
//!
//! A program is straight-line code with forward branches that ends in a loop at `END`. Registers r8-r11 hold the
//! pointers (to a scratch area, in step with the access size, and to video RAM and the store queues, which are reached
//! through the slow path) and the ALU never writes them; r12 and r13 hold what the branches through registers need.
//! Everything else is random.

use dreamcast::cpu::Bus;
use dreamcast::Dreamcast;

const BASE: u32 = 0x8C01_0000;
const SCRATCH: u32 = 0x8C02_0000;
/// Where an exception goes (VBR plus 0x100): both machines are stopped there and their state compared.
const VECTOR: u32 = 0x8C00_0100;
const VRAM: u32 = 0xA400_0000;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// A register the ALU may write.
fn dest(rng: &mut Rng) -> u32 {
    [0, 1, 2, 3, 4, 5, 6, 7, 14, 15][rng.below(10) as usize]
}

/// Any register to read.
fn source(rng: &mut Rng) -> u32 {
    rng.below(16)
}

fn r4(op: u32, n: u32, m: u32, low: u32) -> u16 {
    (op << 12 | n << 8 | m << 4 | low) as u16
}

/// One instruction (or two: some need R0 prepared), as words, not a branch.
fn plain(rng: &mut Rng, pr_clean: &mut bool) -> Vec<u16> {
    let _ = &pr_clean;
    let (n, m) = (dest(rng), source(rng));
    let imm = rng.below(256);
    // A pointer register for an access of this size (1, 2, 4): they never change except by their own steps.
    let ptr = |size: u32| 10 - size.trailing_zeros();
    match rng.below(66) {
        0 => vec![r4(0x6, n, m, 3)],                         // mov Rm,Rn
        1 => vec![(0xE000 | n << 8 | imm) as u16],            // mov #imm,Rn
        2 => vec![(0x7000 | n << 8 | imm) as u16],            // add #imm,Rn
        3 => vec![r4(0x3, n, m, 0xC)],                       // add
        4 => vec![r4(0x3, n, m, 0x8)],                       // sub
        5 => vec![r4(0x3, n, m, [0xA, 0xE][rng.below(2) as usize])], // subc, addc
        6 => vec![r4(0x3, n, m, [0xB, 0xF][rng.below(2) as usize])], // subv, addv
        7 => vec![r4(0x2, n, m, [9, 0xA, 0xB, 0xD][rng.below(4) as usize])], // and xor or xtrct
        8 => vec![r4(0x2, n, m, 8)],                         // tst
        9 => vec![r4(0x3, n, m, [0, 2, 3, 6, 7][rng.below(5) as usize])], // cmp/..
        10 => vec![(0x8800 | imm) as u16],                   // cmp/eq #imm,R0
        11 => vec![(0xC800 | imm) as u16],                   // tst #imm,R0
        12 => vec![(0xC900 | imm) as u16, (0xCA00 | rng.below(256)) as u16, (0xCB00 | rng.below(256)) as u16], // and xor or #imm,R0
        13 => vec![r4(0x6, n, m, [7, 8, 9, 0xA, 0xB, 0xC, 0xD, 0xE, 0xF][rng.below(9) as usize])], // not swap negc neg ext
        14 => vec![(0x4000 | n << 8 | [0x00, 0x01, 0x04, 0x05, 0x08, 0x09, 0x10, 0x11, 0x15, 0x18, 0x19, 0x21, 0x24, 0x25, 0x28, 0x29][rng.below(16) as usize]) as u16], // shifts rotates dt cmp/pz pl
        15 => vec![r4(0x0, n, m, 7)],                        // mul.l
        16 => vec![r4(0x3, n, m, [5, 0xD][rng.below(2) as usize])], // dmulu.l dmuls.l
        17 => vec![r4(0x2, n, m, [0xE, 0xF][rng.below(2) as usize])], // mulu.w muls.w
        18 => vec![(0x0008 | [0, 0x10, 0x20][rng.below(3) as usize]) as u16], // clrt sett clrmac
        19 => vec![(0x0029 | n << 8) as u16],                // movt
        20 => vec![(0x000A | n << 8 | rng.below(2) << 4) as u16], // sts mach, macl
        21 => vec![(0x400A | m << 8 | rng.below(2) << 4) as u16], // lds Rm,mach / macl
        22 => vec![0x0009],                         // nop
        // Loads and stores through the scratch pointers.
        23 => {
            let (size, signed) = [(4, false), (2, true), (1, true)][rng.below(3) as usize];
            let disp = rng.below(16);
            match size {
                4 => vec![r4(0x5, n, ptr(4), disp)],                   // mov.l @(disp,Rm),Rn
                2 => vec![(0x8500 | ptr(2) << 4 | disp) as u16],       // mov.w @(disp,Rm),R0
                _ => vec![(0x8400 | ptr(1) << 4 | disp) as u16],       // mov.b @(disp,Rm),R0
            }
            .into_iter()
            .chain(signed.then_some(0).iter().map(|_| 0x0009))
            .collect()
        }
        24 => vec![r4(0x1, ptr(4), source(rng), rng.below(16))],       // mov.l Rm,@(disp,Rn)
        25 => vec![(0x8000 | ptr(1) << 4 | rng.below(16)) as u16],     // mov.b R0,@(disp,Rm)
        26 => vec![(0x8100 | ptr(2) << 4 | rng.below(16)) as u16],     // mov.w R0,@(disp,Rm)
        27 => vec![r4(0x6, n, ptr(4), 2)],                             // mov.l @Rm,Rn
        28 => vec![r4(0x6, n, ptr(2), 1)],                             // mov.w @Rm,Rn
        29 => vec![r4(0x6, n, ptr(1), 0)],                             // mov.b @Rm,Rn
        30 => vec![r4(0x2, ptr(4), source(rng), 2)],                   // mov.l Rm,@Rn
        31 => vec![r4(0x2, ptr(2), source(rng), 1)],                   // mov.w Rm,@Rn
        32 => vec![r4(0x2, ptr(1), source(rng), 0)],                   // mov.b Rm,@Rn
        // Post-increment loads and pre-decrement stores, each pointer in its own size's steps.
        33 => vec![r4(0x6, n, ptr(4), 6)],                             // mov.l @Rm+,Rn
        34 => vec![r4(0x6, n, ptr(2), 5)],                             // mov.w @Rm+,Rn
        35 => vec![r4(0x6, n, ptr(1), 4)],                             // mov.b @Rm+,Rn
        36 => vec![r4(0x2, ptr(4), source(rng), 6)],                   // mov.l Rm,@-Rn
        37 => vec![r4(0x2, ptr(2), source(rng), 5)],                   // mov.w Rm,@-Rn
        38 => vec![r4(0x2, ptr(1), source(rng), 4)],                   // mov.b Rm,@-Rn
        // R0-indexed, with R0 made small and aligned first.
        39 => {
            let k = rng.below(32) & !3;
            let load = rng.below(2) == 0;
            let low = [(0xC, 1), (0xD, 2), (0xE, 4)][rng.below(3) as usize];
            let (code, size) = low;
            let access = if load { r4(0x0, n.max(1), ptr(size), code) } else { r4(0x0, ptr(size), source(rng), 4 + (code - 0xC)) };
            vec![(0xE000 | k) as u16, access]
        }
        // GBR-relative: GBR points into the scratch area.
        40 => vec![(0xC000 | [0, 1, 2][rng.below(3) as usize] << 8 | rng.below(16)) as u16], // mov.b/w/l R0,@(disp,GBR)
        41 => vec![(0xC400 | [0, 1, 2][rng.below(3) as usize] << 8 | rng.below(16)) as u16], // mov.b/w/l @(disp,GBR),R0
        42 => vec![(0x4013 | ptr(4) << 8) as u16],                      // stc.l gbr,@-Rn
        43 => vec![(0x4017 | ptr(4) << 8) as u16, 0x491E], // ldc.l @Rm+,gbr (random), then ldc r9,gbr: GBR is a pointer again
        44 => vec![(0x0012 | n << 8) as u16],                           // stc gbr,Rn
        // PC-relative constants.
        45 => vec![(0xD000 | n << 8 | rng.below(24)) as u16],           // mov.l @(disp,PC),Rn
        46 => vec![(0x9000 | n << 8 | rng.below(24)) as u16],           // mov.w @(disp,PC),Rn
        47 => vec![(0xC700 | rng.below(24)) as u16],                    // mova
        // STS.L / LDS.L of the system registers, through the pointer for words.
        48 => vec![(0x4002 | ptr(4) << 8 | [0x00, 0x10, 0x20][rng.below(3) as usize]) as u16],
        49 => vec![(0x4006 | ptr(4) << 8 | [0x00, 0x10][rng.below(2) as usize]) as u16],
        // The slow path: video RAM and the store queues.
        50 => vec![r4(0x6, n, 11, 2)],                                  // mov.l @r11,Rn (VRAM)
        51 => vec![r4(0x2, 11, source(rng), 2)],                        // mov.l Rm,@r11
        // What the interpreter does: divides, string compare, shifts by register, flags, the FPU.
        52 => vec![r4(0x3, n, m, 4)],                                   // div1
        53 => vec![r4(0x2, n, m, 7), r4(0x3, n, m, 4)],                 // div0s, div1
        54 => vec![r4(0x2, n, m, 0xC)],                                 // cmp/str
        55 => vec![r4(0x4, n, m, [0xC, 0xD][rng.below(2) as usize])],   // shad, shld
        56 => vec![0xF000 | ((n & 7) << 9) as u16 | (((m & 7) << 5) as u16) | [0, 1, 2, 3][rng.below(4) as usize]], // fadd fsub fmul fdiv
        57 => vec![0x0019, r4(0x3, n, m, 4)],                           // div0u, div1
        // Floating point: moves (through the pointers too), constants, conversions, mode changes.
        58 => vec![0xF00C | (rng.below(16) << 8) as u16 | (rng.below(16) << 4) as u16], // fmov FRm,FRn
        59 => vec![0xF008 | (rng.below(16) << 8) as u16 | (ptr(4) << 4) as u16],         // fmov.s @Rm,FRn
        60 => vec![0xF00A | (ptr(4) << 8) as u16 | (rng.below(16) << 4) as u16],         // fmov.s FRm,@Rn
        61 => vec![0xF009 | (rng.below(16) << 8) as u16 | (ptr(4) << 4) as u16],         // fmov.s @Rm+,FRn
        62 => vec![0xF00B | (ptr(4) << 8) as u16 | (rng.below(16) << 4) as u16],         // fmov.s FRm,@-Rn
        63 => vec![0xF00D | (rng.below(16) << 8) as u16 | [0x80, 0x90, 0x20, 0x30, 0x40, 0x50, 0x00, 0x10][rng.below(8) as usize] as u16], // fldi0 fldi1 float ftrc fneg fabs fsts flds
        64 => vec![[0xF3FD, 0xFBFD, 0xF3FD, 0xFBFD, 0x405A | (n << 8) as u16][rng.below(5) as usize]], // fschg frchg lds Rn,FPUL
        _ => vec![[0xF004 | (rng.below(16) << 8) as u16 | (rng.below(16) << 4) as u16, 0xF005 | (rng.below(16) << 8) as u16 | (rng.below(16) << 4) as u16, 0xF00E | (rng.below(16) << 8) as u16 | (rng.below(16) << 4) as u16, 0xF0ED | (rng.below(4) << 10) as u16 | (rng.below(4) << 8) as u16, 0xF1FD | (rng.below(4) << 10) as u16][rng.below(5) as usize]], // fcmp/eq fcmp/gt fmac fipr ftrv
    }
}

/// The word in a delay slot: mostly any plain instruction, sometimes one that is illegal there (a branch or a
/// PC-relative load), which the interpreter turns into an exception.
fn slot_word(rng: &mut Rng, pr_clean: &mut bool) -> u16 {
    if rng.below(12) == 0 {
        return [0xA002, 0x8B01, 0x4D2B, 0xD102, 0x9102, 0xC703][rng.below(6) as usize];
    }
    plain(rng, pr_clean)[0]
}

struct Program {
    words: Vec<u16>,
}

fn generate(rng: &mut Rng) -> Program {
    let target_len = 6 + rng.below(40) as usize;
    let mut words: Vec<u16> = Vec::new();
    let mut pr_clean = true;
    let mut braf_used = false;
    // Branch fixups: (index of the branch word, kind), resolved once the length is known.
    let mut fixups: Vec<(usize, u8)> = Vec::new();
    while words.len() < target_len {
        match rng.below(40) {
            0 => {
                // BT / BF, forward.
                fixups.push((words.len(), if rng.below(2) == 0 { 0 } else { 1 }));
                words.push(0);
            }
            1 => {
                // BT/S / BF/S with a plain slot.
                fixups.push((words.len(), if rng.below(2) == 0 { 2 } else { 3 }));
                words.push(0);
                words.push(slot_word(rng, &mut pr_clean));
            }
            2 => {
                // BRA / BSR with a plain slot.
                let bsr = rng.below(3) == 0;
                if bsr {
                    pr_clean = false;
                }
                fixups.push((words.len(), if bsr { 5 } else { 4 }));
                words.push(0);
                words.push(slot_word(rng, &mut pr_clean));
            }
            3 if !braf_used => {
                // BRAF r12 / BSRF r12: r12 is set so that it ends at END.
                braf_used = true;
                let bsrf = rng.below(3) == 0;
                if bsrf {
                    pr_clean = false;
                }
                fixups.push((words.len(), if bsrf { 7 } else { 6 }));
                words.push(0);
                words.push(slot_word(rng, &mut pr_clean));
            }
            4 => {
                // JMP / JSR @r13.
                let jsr = rng.below(3) == 0;
                if jsr {
                    pr_clean = false;
                }
                words.push(if jsr { 0x4D0B } else { 0x4D2B });
                words.push(slot_word(rng, &mut pr_clean));
            }
            5 if pr_clean => {
                // RTS (PR is END).
                words.push(0x000B);
                words.push(slot_word(rng, &mut pr_clean));
            }
            _ => {
                let p = plain(rng, &mut pr_clean);
                words.extend(p);
            }
        }
    }
    // The tail: END is a loop on itself. A nop first, so that END is never the delay slot of the last branch (the
    // interpreter's run could stop between the branch and END, the recompiler never does).
    words.push(0x0009);
    let end = words.len();
    words.extend([0xAFFE, 0x0009]); // bra END; nop (the displacement of -2 is the instruction itself)
    // Resolve the branches to a later instruction (or END).
    let mut braf_site = None;
    for (at, kind) in fixups {
        let max_ahead = end - at;
        let ahead = if max_ahead <= 2 { max_ahead } else { 2 + rng.below(max_ahead as u32 - 1) as usize };
        let target = at + ahead;
        // The displacement counts from the instruction after the delay slot or, for BT/BF, after the instruction.
        let disp = target as i32 - (at as i32 + 2);
        let d8 = (disp & 0xFF) as u16;
        let d12 = (disp & 0xFFF) as u16;
        words[at] = match kind {
            0 => 0x8900 | d8,
            1 => 0x8B00 | d8,
            2 => 0x8D00 | d8,
            3 => 0x8F00 | d8,
            4 => 0xA000 | d12,
            5 => 0xB000 | d12,
            _ => {
                braf_site = Some(at);
                if kind == 6 { 0x0C23 } else { 0x0C03 }
            }
        };
        // A branch without a slot (BT/BF) displaces from the next instruction.
        if kind < 2 {
            let disp = target as i32 - (at as i32 + 2);
            words[at] = if kind == 0 { 0x8900 } else { 0x8B00 } | (disp & 0xFF) as u16;
        }
    }
    let _ = braf_site;
    Program { words }
}

fn make(program: &Program, rng_seed: u64, jit: bool) -> Dreamcast {
    let mut dc = Dreamcast::new();
    dc.jit.enabled = jit;
    for (i, w) in program.words.iter().enumerate() {
        dc.m.write16(BASE + 2 * i as u32, *w).unwrap();
    }
    let end = BASE + 2 * (program.words.len() as u32 - 2);
    // An exception handler that only waits, so that running on past the vector changes nothing.
    dc.m.write16(VECTOR, 0xAFFE).unwrap();
    dc.m.write16(VECTOR + 2, 0x0009).unwrap();
    let mut rng = Rng(rng_seed | 1);
    for i in 0..0x400u32 {
        dc.m.write32(SCRATCH + 4 * i, rng.next()).unwrap();
    }
    dc.cpu.enter_game();
    dc.cpu.pc = BASE;
    for i in 0..16 {
        dc.cpu.r[i] = rng.next() & 0x07FF_FFFF | 0x0400_0000;
    }
    // r8-r10: pointers for 4-, 2- and 1-byte accesses; r11: video RAM; r13: END; r12: the displacement to END.
    dc.cpu.r[8] = SCRATCH + 0x400;
    dc.cpu.r[9] = SCRATCH + 0x800;
    dc.cpu.r[10] = SCRATCH + 0xC00;
    dc.cpu.r[11] = VRAM + 0x100;
    dc.cpu.r[13] = end;
    dc.cpu.gbr = SCRATCH + 0x200;
    dc.cpu.pr = end;
    for bank in 0..2 {
        for i in 0..16 {
            // Mostly ordinary floats, sometimes anything at all.
            dc.cpu.fp[bank][i] = if rng.below(8) == 0 { rng.next() } else { ((rng.below(2000) as f32 - 1000.0) / 8.0).to_bits() };
        }
    }
    dc.cpu.mach = rng.next();
    dc.cpu.macl = rng.next();
    dc.cpu.sr |= rng.next() & 1;
    // BRAF/BSRF r12: the one used is at some index; its distance to END is not known here, so r12 is set per site.
    let braf = program.words.iter().position(|&w| w & 0xFF1F == 0x0003 && (w >> 8 & 15) == 12 || w == 0x0C23 || w == 0x0C03);
    if let Some(at) = braf {
        dc.cpu.r[12] = end.wrapping_sub(BASE + 2 * at as u32 + 4);
    }
    dc
}

/// Runs until the PC is at `end`, `step` cycles at a time (the recompiler chains blocks within that).
fn run_to_end(dc: &mut Dreamcast, end: u32, step: u64) -> bool {
    for _ in 0..4000 {
        if dc.cpu.pc == end || dc.cpu.pc == VECTOR {
            return true;
        }
        dc.run(step);
    }
    dc.cpu.pc == end || dc.cpu.pc == VECTOR
}

fn state(dc: &mut Dreamcast) -> Vec<u32> {
    let mut v: Vec<u32> = dc.cpu.r.to_vec();
    v.extend([dc.cpu.pr, dc.cpu.gbr, dc.cpu.mach, dc.cpu.macl, dc.cpu.sr, dc.cpu.pc, dc.cpu.fpul, dc.cpu.fpscr]);
    v.extend([dc.cpu.spc, dc.cpu.ssr, dc.cpu.sgr, dc.cpu.expevt, dc.cpu.tea, dc.cpu.tra]);
    v.extend(dc.cpu.r_bank);
    v.extend(dc.cpu.fp[0]);
    v.extend(dc.cpu.fp[1]);
    for i in 0..0x400u32 {
        v.push(dc.m.read32(SCRATCH + 4 * i).unwrap());
    }
    for i in 0..0x80u32 {
        v.push(dc.m.read32(VRAM + 4 * i).unwrap());
    }
    v
}

fn main() {
    let mut args = std::env::args().skip(1);
    let programs: u64 = args.next().map(|s| s.parse().unwrap()).unwrap_or(2000);
    let seed: u64 = args.next().map(|s| s.parse().unwrap()).unwrap_or(1);
    if !dreamcast::jit::Jit::supported() {
        println!("this host cannot run the recompiler: only generating programs");
    }
    let (mut ended, mut stuck, mut failures) = (0u64, 0u64, 0u64);
    let (mut runs, mut instructions, mut translated, mut declined, mut cycles) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let only: Option<u64> = std::env::var("FUZZ_ONLY").ok().and_then(|v| v.parse().ok());
    for p in 0..programs {
        if only.is_some_and(|o| o != p) {
            continue;
        }
        let mut rng = Rng((seed << 32 | p).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let program = generate(&mut rng);
        let end = BASE + 2 * (program.words.len() as u32 - 2);
        let init = rng.next() as u64;
        let mut a = make(&program, init, false);
        let a_ended = run_to_end(&mut a, end, 1);
        if !dreamcast::jit::Jit::supported() {
            ended += a_ended as u64;
            continue;
        }
        if std::env::var_os("FUZZ_VERBOSE").is_some() {
            println!("program {p}: {} words, running the recompiler", program.words.len());
            dump(&program);
        }
        let mut b = make(&program, init, true);
        b.jit.trace = only.is_some();
        let b_ended = run_to_end(&mut b, end, 1 + (p % 4) * 24);
        if a_ended != b_ended {
            failures += 1;
            for (i, w) in program.words.iter().enumerate() {
                let (wa, wb) = (a.m.read16(BASE + 2 * i as u32).unwrap(), b.m.read16(BASE + 2 * i as u32).unwrap());
                if wa != *w || wb != *w {
                    println!("  code word {i} at {:08x}: program {w:04x}, interpreter's RAM {wa:04x}, recompiler's RAM {wb:04x}", BASE + 2 * i as u32);
                }
            }
            println!("  recompiler: pc {:08x}, {:?}", b.cpu.pc, b.jit.stats);
            println!("program {p}: the interpreter {} END, the recompiler {}", if a_ended { "reached" } else { "missed" }, if b_ended { "reached it" } else { "missed it" });
            dump(&program);
            continue;
        }
        if !a_ended {
            stuck += 1;
            continue;
        }
        ended += 1;
        runs += b.jit.stats.runs;
        instructions += b.jit.stats.instructions;
        translated += b.jit.stats.translated;
        declined += b.jit.stats.declined;
        cycles += a.m.cycles;
        let (sa, sb) = (state(&mut a), state(&mut b));
        if sa != sb {
            failures += 1;
            let first = sa.iter().zip(&sb).position(|(x, y)| x != y).unwrap();
            println!("program {p} (seed {seed}): state differs at word {first}: interpreter {:#x}, recompiler {:#x}", sa[first], sb[first]);
            println!("  words 0-15 are r0-r15, then pr gbr mach macl sr pc fpul fpscr, spc ssr sgr expevt tea tra, the other bank's r0-r7, fr0-15, xf0-15, the scratch area, video RAM");
            for (i, (x, y)) in sa.iter().zip(&sb).enumerate().filter(|(i, (x, y))| x != y && (*i < 8 || (16..30).contains(i))).take(14) {
                println!("  word {i}: interpreter {x:#x}, recompiler {y:#x}");
            }
            dump(&program);
            if failures > 5 {
                break;
            }
        }
    }
    println!("{programs} programs: {ended} reached END and agreed, {stuck} ran out of steps in both, {failures} differed");
    println!("the recompiler: {translated} blocks, {runs} runs, {instructions} of the {cycles} instructions in line, {declined} turns left to the interpreter");
    if failures > 0 {
        std::process::exit(1);
    }
}

fn dump(program: &Program) {
    for (i, w) in program.words.iter().enumerate() {
        println!("  {:08x}: {w:04x}", BASE + 2 * i as u32);
    }
}
