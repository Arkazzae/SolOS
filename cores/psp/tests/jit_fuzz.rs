//! The JIT against the interpreter on random programs: seeded streams of the integer
//! instructions the JIT compiles (ALU, shifts and rotates, EXT/INS/BSHFL, MOVZ/MOVN, HI/LO and
//! the multiplies and divides, loads and stores into a data page, COP1 moves and arithmetic) and
//! of branches of every shape with their delay slots, run once without the JIT and once with it
//! and compared for registers, HI/LO, pc, next_pc, the instruction count, the stop or error and
//! the data page. Where no JIT compiles blocks (any target without one) both runs are the
//! interpreter's and the test passes trivially; on a board it is the broad check
//! `tests/jit.rs`'s hand-written programs are not.
//!
//! Failures print the seed and the program, so one seed can be replayed:
//! `JIT_FUZZ_SEED=123 cargo test --test jit_fuzz`.

use psp::{CpuError, Psp, RunResult};

const ENTRY: u32 = 0x0880_0000;
const DATA: u32 = 0x0881_0000;
const DATA_WORDS: usize = 64;
const SYSCALL: u32 = 0x0000_000c | (0x42 << 6);

/// xorshift64*: enough randomness for test programs, and the same on every target.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 32) as u32
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
    fn chance(&mut self, percent: u32) -> bool {
        self.below(100) < percent
    }
}

const fn imm(op: u32, rs: u32, rt: u32, value: u32) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | (value & 0xffff)
}
const fn reg(rs: u32, rt: u32, rd: u32, sa: u32, funct: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct
}
const fn special3(rs: u32, rt: u32, rd: u32, sa: u32, funct: u32) -> u32 {
    (31 << 26) | (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct
}
const fn cop1(rs: u32, rt: u32, rd: u32) -> u32 {
    (17 << 26) | (rs << 21) | (rt << 16) | (rd << 11)
}

/// The registers programs compute with: not $zero, not the data base ($s0 = 16), not $sp or $ra.
fn any_reg(rng: &mut Rng) -> u32 {
    const REGS: [u32; 22] = [
        1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 22, 23,
    ];
    REGS[rng.below(REGS.len() as u32) as usize]
}
/// A source: any of those, or $zero now and then.
fn src(rng: &mut Rng) -> u32 {
    if rng.chance(8) { 0 } else { any_reg(rng) }
}

/// One instruction that is neither a branch nor a delay slot's trouble.
fn straight(rng: &mut Rng) -> u32 {
    let (rs, rt, rd) = (src(rng), src(rng), any_reg(rng));
    match rng.below(100) {
        // Register ALU: ADD and SUB trap on overflow, so rarely.
        0..=2 => reg(rs, rt, rd, 0, [0x20, 0x22][rng.below(2) as usize]),
        3..=24 => reg(
            rs,
            rt,
            rd,
            0,
            [0x21, 0x23, 0x24, 0x25, 0x26, 0x27, 0x2a, 0x2b, 0x2c, 0x2d][rng.below(10) as usize],
        ),
        // Immediates.
        25..=30 => imm(9, rs, rt.max(1), rng.next()),
        31..=33 => imm(
            [10, 11][rng.below(2) as usize],
            rs,
            any_reg(rng),
            rng.next(),
        ),
        34..=38 => imm(
            [12, 13, 14][rng.below(3) as usize],
            rs,
            any_reg(rng),
            rng.next(),
        ),
        39..=40 => imm(8, rs, any_reg(rng), rng.below(40)),
        41..=44 => imm(15, 0, any_reg(rng), rng.next()),
        // Shifts and rotates.
        45..=49 => reg(
            rng.below(2),
            rt,
            rd,
            rng.below(32),
            [0x00, 0x02, 0x03][rng.below(3) as usize],
        ),
        50..=53 => reg(
            rs,
            rt,
            rd,
            rng.below(2),
            [0x04, 0x06, 0x07][rng.below(3) as usize],
        ),
        // EXT, INS, BSHFL.
        54..=56 => {
            let pos = rng.below(32);
            special3(rs, any_reg(rng), rng.below(32 - pos), pos, 0)
        }
        57..=59 => {
            let lsb = rng.below(32);
            special3(rs, any_reg(rng), lsb + rng.below(32 - lsb), lsb, 4)
        }
        60..=62 => special3(
            0,
            rt,
            rd,
            [2, 3, 5, 16, 20, 24, 25, 27][rng.below(8) as usize],
            0x20,
        ),
        // CLZ, CLO, MOVZ, MOVN.
        63..=64 => reg(rs, 0, rd, 0, [0x16, 0x17][rng.below(2) as usize]),
        65..=68 => reg(rs, rt, rd, 0, [0x0a, 0x0b][rng.below(2) as usize]),
        // HI/LO: the moves, the multiplies and the divides.
        69..=71 => reg(rs, 0, rd, 0, [0x10, 0x12][rng.below(2) as usize]),
        72..=73 => reg(rs, 0, 0, 0, [0x11, 0x13][rng.below(2) as usize]),
        74..=77 => reg(
            rs,
            rt,
            0,
            0,
            [0x18, 0x19, 0x1c, 0x1d, 0x2e, 0x2f][rng.below(6) as usize],
        ),
        78..=79 => reg(rs, rt, 0, 0, [0x1a, 0x1b][rng.below(2) as usize]),
        // Loads and stores through $s0: mostly aligned, sometimes not, rarely off the page.
        80..=94 => {
            let width_op = [
                (32, 1),
                (33, 2),
                (35, 4),
                (36, 1),
                (37, 2),
                (40, 1),
                (41, 2),
                (43, 4),
            ];
            let (op, width) = width_op[rng.below(8) as usize];
            let offset = if rng.chance(4) {
                rng.below(DATA_WORDS as u32 * 4 + 16)
            } else {
                rng.below(DATA_WORDS as u32) * 4 + if rng.chance(90) { 0 } else { rng.below(4) }
            } & !(if rng.chance(95) { width - 1 } else { 0 });
            imm(op, 16, any_reg(rng), offset)
        }
        // COP1: MTC1, MFC1, single-precision arithmetic, LWC1, SWC1.
        95 => cop1(4, rt, rng.below(32)),
        96 => cop1(0, any_reg(rng), rng.below(32)),
        97 => {
            (17 << 26)
                | (16 << 21)
                | (rng.below(32) << 16)
                | (rng.below(32) << 11)
                | (rng.below(32) << 6)
                | [0, 1, 2][rng.below(3) as usize]
        }
        _ => imm(
            [49, 57][rng.below(2) as usize],
            16,
            rng.below(32),
            rng.below(DATA_WORDS as u32) * 4,
        ),
    }
}

/// A random program: straight-line runs, branch pairs of every kind and their targets (always
/// forward, so every run ends), jumps through registers, and the SYSCALL that stops it.
fn program(rng: &mut Rng, length: usize) -> Vec<u32> {
    let mut words: Vec<u32> = Vec::new();
    // Start with the data base and some register values to compute with.
    words.push(imm(15, 0, 16, DATA >> 16));
    for r in [
        8, 9, 10, 11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 22, 23, 1, 2, 3, 4, 5, 6, 7,
    ] {
        words.push(imm(if rng.chance(50) { 9 } else { 15 }, 0, r, rng.next()));
        if rng.chance(50) {
            words.push(imm(13, r, r, rng.next()));
        }
    }
    while words.len() < length {
        match rng.below(100) {
            0..=69 => words.push(straight(rng)),
            70..=89 => {
                // A conditional branch and its slot, over `skip` words, then those words follow.
                let skip = 1 + rng.below(4);
                let (rs, rt) = (src(rng), src(rng));
                let word = match rng.below(5) {
                    0 => imm(4 + rng.below(2) + 16 * rng.below(2), rs, rt, skip),
                    1 => imm(6 + rng.below(2) + 16 * rng.below(2), rs, 0, skip),
                    2 => imm(1, rs, [0, 1, 2, 3][rng.below(4) as usize], skip),
                    3 => imm(1, rs, [16, 17, 18, 19][rng.below(4) as usize], skip),
                    _ => (17 << 26) | (8 << 21) | (rng.below(4) << 16) | skip,
                };
                words.push(word);
                // A slot that is rarely a hazard: a branch in a slot, or an instruction the JIT leaves out.
                words.push(match rng.below(100) {
                    0 => imm(4, 0, 0, 1),
                    1 => imm(34, 16, any_reg(rng), 0),
                    _ => straight(rng),
                });
                for _ in 0..skip {
                    words.push(straight(rng));
                }
            }
            90..=94 => {
                // J or JAL to a few words on.
                let skip = 1 + rng.below(4);
                let target = ENTRY + 4 * (words.len() as u32 + 1 + skip);
                words.push(((2 + rng.below(2)) << 26) | ((target >> 2) & 0x03ff_ffff));
                words.push(straight(rng));
                for _ in 0..skip {
                    words.push(straight(rng));
                }
            }
            _ => {
                // JR or JALR through $t9, loaded with the address of a word a few on.
                let skip = 1 + rng.below(4);
                let target = ENTRY + 4 * (words.len() as u32 + 3 + skip);
                words.push(imm(15, 0, 25, target >> 16));
                words.push(imm(13, 25, 25, target));
                words.push(reg(
                    25,
                    0,
                    if rng.chance(50) { 31 } else { any_reg(rng) },
                    0,
                    8 + rng.below(2),
                ));
                words.push(straight(rng));
                for _ in 0..skip {
                    words.push(straight(rng));
                }
            }
        }
    }
    // A few words of padding past the last target, and the stop.
    for _ in 0..6 {
        words.push(straight(rng));
    }
    words.push(SYSCALL);
    words
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    first: Result<RunResult, CpuError>,
    second: Result<RunResult, CpuError>,
    instructions: u64,
    registers: Vec<u32>,
    hi: u32,
    lo: u32,
    pc: u32,
    next_pc: u32,
    fpu: ([u32; 32], u32),
    data: Vec<u32>,
}

/// Runs `words` in a fresh machine, with or without the JIT; (what it left, whether blocks compiled).
fn run(words: &[u32], seed: u64, jit: bool) -> (Snapshot, bool) {
    let mut bytes = Vec::with_capacity(4 * words.len());
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    let mut psp = Psp::new(ENTRY);
    psp.memory_mut()
        .load(ENTRY, &bytes)
        .expect("RAM takes the code");
    // Known data for the loads.
    let mut rng = Rng(seed ^ 0x9e37_79b9_7f4a_7c15);
    for i in 0..DATA_WORDS as u32 {
        psp.memory_mut()
            .write_u32(DATA + 4 * i, rng.next())
            .unwrap();
    }
    psp.set_jit(jit);
    // Twice: the budget may end inside a block, and the second run resumes there.
    let first = psp.run(1 + rng.below(words.len() as u32 + 30) as u64);
    let second = psp.run(4000);
    let compiled = !psp.jit_blocks().is_empty();
    let snapshot = Snapshot {
        first,
        second,
        instructions: psp.instructions(),
        registers: psp.cpu().r.to_vec(),
        hi: psp.cpu().hi,
        lo: psp.cpu().lo,
        pc: psp.cpu().pc,
        next_pc: psp.cpu().next_pc,
        fpu: (psp.cpu().fpu.r, psp.cpu().fpu.fcr31),
        data: (0..DATA_WORDS as u32)
            .map(|i| psp.memory().read_u32(DATA + 4 * i).unwrap())
            .collect(),
    };
    (snapshot, compiled)
}

fn check(seed: u64) -> bool {
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let length = 40 + rng.below(160) as usize;
    let words = program(&mut rng, length);
    let (reference, _) = run(&words, seed, false);
    let (jit, compiled) = run(&words, seed, true);
    if !compiled && std::env::var_os("JIT_FUZZ_VERBOSE").is_some() {
        eprintln!(
            "seed {seed}: no blocks; first {:?} second {:?} after {} instructions",
            jit.first, jit.second, jit.instructions
        );
    }
    if jit != reference {
        let listing: Vec<String> = words
            .iter()
            .enumerate()
            .map(|(i, w)| format!("{:3}: {w:08x}", i))
            .collect();
        panic!(
            "seed {seed}: the JIT differs from the interpreter\n{}\n jit:       {jit:?}\n reference: {reference:?}",
            listing.join("\n")
        );
    }
    compiled
}

#[test]
fn random_programs_run_the_same_with_and_without_the_jit() {
    let seeds: Vec<u64> = match std::env::var("JIT_FUZZ_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
    {
        Some(seed) => vec![seed],
        // Each machine maps 16 MiB of code memory it never gives back, so a 32-bit process runs out
        // of address space past about 250 of them (two a program).
        None => (1..=100).collect(),
    };
    let mut compiled = 0;
    for &seed in &seeds {
        compiled += u32::from(check(seed));
    }
    // Where blocks compile at all, nearly every program should have used them.
    let mut probe = Psp::new(ENTRY);
    probe.set_jit(true);
    if probe.jit_enabled() {
        assert!(
            compiled as usize * 10 >= seeds.len() * 9,
            "only {compiled} of {} programs compiled blocks",
            seeds.len()
        );
    }
}
