//! The JIT against the interpreter, the reference: hand-assembled programs
//! run with the JIT and without it, for the same registers, memory,
//! instruction counts, stops and errors. On 32-bit ARM the JIT must also
//! have compiled blocks, so the comparison is not of the interpreter with
//! itself; elsewhere both runs are the interpreter's, since `set_jit(true)`
//! stays off where blocks never compile.

use psp::{CpuError, Psp, RunResult};

const ENTRY: u32 = 0x0880_0000;
const DATA: u32 = 0x0881_0000;
/// syscall $0x42 and break $0x99: where a program stops.
const SYSCALL: u32 = 0x0000_000c | (0x42 << 6);
const BREAK: u32 = 0x0000_000d | (0x99 << 6);

const fn imm(op: u32, rs: u32, rt: u32, value: i16) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | (value as u16 as u32)
}

const fn reg(rs: u32, rt: u32, rd: u32, sa: u32, funct: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct
}

const fn cop1(rs: u32, rt: u32, rd: u32) -> u32 {
    (17 << 26) | (rs << 21) | (rt << 16) | (rd << 11)
}

/// COP1 arithmetic: ft, fs, fd and the single-precision function.
const fn cop1_r(ft: u32, fs: u32, fd: u32, funct: u32) -> u32 {
    (17 << 26) | (16 << 21) | (ft << 16) | (fs << 11) | (fd << 6) | funct
}

/// BC1F (rt 0) / BC1T (rt 1): the offset fills the low halfword.
const fn bc1(rt: u32, offset: i16) -> u32 {
    (17 << 26) | (8 << 21) | (rt << 16) | (offset as u16 as u32)
}

const fn special3(rs: u32, rt: u32, rd: u32, sa: u32, funct: u32) -> u32 {
    (31 << 26) | (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct
}

const fn jump(link: bool, target: u32) -> u32 {
    ((if link { 3 } else { 2 }) << 26) | ((target >> 2) & 0x03ff_ffff)
}

/// What one machine did: its two runs and everything it left behind.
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

fn snapshot(
    psp: &Psp,
    first: Result<RunResult, CpuError>,
    second: Result<RunResult, CpuError>,
) -> Snapshot {
    Snapshot {
        first,
        second,
        instructions: psp.instructions(),
        registers: psp.cpu().r.to_vec(),
        hi: psp.cpu().hi,
        lo: psp.cpu().lo,
        pc: psp.cpu().pc,
        next_pc: psp.cpu().next_pc,
        fpu: (psp.cpu().fpu.r, psp.cpu().fpu.fcr31),
        data: (0..16).map(|i| psp.memory().read_u32(DATA + 4 * i).unwrap()).collect(),
    }
}

/// Runs `words` at `entry` for `budget` instructions and then `more` more,
/// once with the JIT and once without; returns (interpreter, JIT, blocks).
fn runs_at(entry: u32, words: &[u32], budget: u64, more: u64) -> (Snapshot, Snapshot, usize) {
    let mut bytes = Vec::with_capacity(4 * words.len());
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    let mut snapshots = Vec::new();
    let mut blocks = 0;
    for jit in [false, true] {
        let mut psp = Psp::new(entry);
        psp.memory_mut().load(entry, &bytes).expect("RAM takes the code");
        psp.set_jit(jit);
        let first = psp.run(budget);
        let second = psp.run(more);
        blocks = psp.jit_blocks().len();
        snapshots.push(snapshot(&psp, first, second));
    }
    let mut snapshots = snapshots.into_iter();
    let reference = snapshots.next().unwrap();
    let jit = snapshots.next().unwrap();
    (reference, jit, blocks)
}

/// `runs_at` where every program starts, asserting the two agree.
fn same_at(entry: u32, words: &[u32], budget: u64, more: u64) -> Snapshot {
    let (reference, jit, blocks) = runs_at(entry, words, budget, more);
    if cfg!(target_arch = "arm") {
        assert!(blocks > 0, "the JIT compiled nothing ({blocks} blocks)");
    }
    assert_eq!(jit, reference, "the JIT differs from the interpreter");
    reference
}

fn same(words: &[u32]) -> Snapshot {
    same_at(ENTRY, words, 2000, 511)
}

#[test]
fn guest_stores_preserve_ll_across_batches_but_host_writes_cancel_it() {
    let words = [
        imm(48, 1, 2, 0), // ll  $2, 0($1)
        imm(43, 1, 2, 4), // sw  $2, 4($1)
        imm(9, 0, 3, 42), // addiu $3, $zero, 42
        imm(56, 1, 3, 0), // sc  $3, 0($1)
    ];
    let code: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    for jit in [false, true] {
        for split in 1..=4 {
            for intervene in [false, true] {
                let mut psp = Psp::new(ENTRY);
                psp.set_jit(jit);
                psp.memory_mut().load(ENTRY, &code).unwrap();
                psp.memory_mut().write_u32(DATA, 7).unwrap();
                psp.cpu_mut().r[1] = DATA;
                psp.cpu_mut().r[0] = 123;
                psp.run(split).unwrap();
                if intervene && split < 4 {
                    psp.memory_mut().write_u32(DATA, 9).unwrap();
                }
                psp.run(4 - split).unwrap();
                let success = !intervene || split == 4;
                assert_eq!(psp.cpu().r[0], 0);
                assert_eq!(psp.cpu().r[3], u32::from(success));
                assert_eq!(psp.memory().read_u32(DATA).unwrap(), if success { 42 } else { 9 });
                assert_eq!(psp.memory().read_u32(DATA + 4).unwrap(), 7);
            }
        }
    }
}

/// addiu/ori/addi and the register ALU, including the Allegrex max/min and
/// the immediates that zero-extend where the interpreter says they do.
const ARITHMETIC: &[u32] = &[
    imm(9, 0, 8, -1),       // 0: addiu $t0, $zero, -1
    imm(13, 0, 9, 0x1234),  // 1: ori $t1, $zero, 0x1234
    imm(8, 8, 10, 100),     // 2: addi $t2, $t0, 100
    imm(9, 8, 11, 1),       // 3: addiu $t3, $t0, 1
    reg(8, 9, 12, 0, 0x21), // 4: addu $t4, $t0, $t1
    reg(8, 9, 13, 0, 0x23), // 5: subu $t5, $t0, $t1
    reg(8, 9, 14, 0, 0x24), // 6: and $t6, $t0, $t1
    reg(8, 9, 15, 0, 0x25), // 7: or $t7, $t0, $t1
    reg(8, 9, 16, 0, 0x26), // 8: xor $t8, $t0, $t1
    reg(8, 9, 17, 0, 0x27), // 9: nor $t9, $t0, $t1
    reg(8, 9, 18, 0, 0x2a), // 10: slt $s0, $t0, $t1
    reg(8, 9, 19, 0, 0x2b), // 11: sltu $s1, $t0, $t1
    imm(10, 8, 20, 100),    // 12: slti $s2, $t0, 100
    imm(11, 8, 21, 100),    // 13: sltiu $s3, $t0, 100
    imm(12, 8, 22, 0xff),   // 14: andi $s4, $t0, 0xff
    imm(14, 8, 23, 0xff),   // 15: xori $s5, $t0, 0xff
    imm(15, 0, 24, 0xdeadu16 as i16), // 16: lui $s6, 0xdead
    imm(9, 24, 24, -16657), // 17: addiu $s6, $s6, 0xbeef (sign-extended)
    reg(8, 9, 25, 0, 0x2c), // 18: max $s7, $t0, $t1
    reg(8, 9, 30, 0, 0x2d), // 19: min $fp, $t0, $t1
    SYSCALL,
];

#[test]
fn arithmetic_and_immediates() {
    let done = same(ARITHMETIC);
    assert_eq!(done.first.unwrap().instructions, ARITHMETIC.len() as u64);
}

/// MULT/MULTU/MADD/MSUB and DIV's edge cases: by zero, and the signed
/// minimum over -1, into HI and LO exactly as the interpreter leaves them.
const MULTIPLY_DIVIDE: &[u32] = &[
    imm(9, 0, 8, 7),        // 0: addiu $t0, $zero, 7
    imm(9, 0, 9, -3),       // 1: addiu $t1, $zero, -3
    reg(8, 9, 0, 0, 0x18),  // 2: mult $t0, $t1
    reg(0, 0, 10, 0, 0x10), // 3: mfhi $t2
    reg(0, 0, 11, 0, 0x12), // 4: mflo $t3
    reg(8, 9, 0, 0, 0x1a),  // 5: div $t0, $t1
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    reg(9, 0, 0, 0, 0x1a),  // 8: div $t1, $zero (negative dividend)
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    reg(9, 0, 0, 0, 0x1b),  // 11: divu $t1, $zero (a dividend over 16 bits)
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    imm(15, 0, 12, 0x8000u16 as i16), // 14: lui $t4, 0x8000 (the signed minimum)
    imm(9, 0, 13, -1),      // 15: addiu $t5, $zero, -1
    reg(12, 13, 0, 0, 0x1a), // 16: div $t4, $t5 (minimum over -1)
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    reg(8, 9, 0, 0, 0x1c),  // 19: madd $t0, $t1
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    reg(8, 9, 0, 0, 0x2e),  // 22: msub $t0, $t1
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    reg(8, 9, 0, 0, 0x19),  // 25: multu $t0, $t1
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    imm(9, 0, 14, 100),     // 28: addiu $t6, $zero, 100
    imm(9, 0, 15, 0),       // 29: addiu $t7, $zero, 0
    reg(14, 15, 0, 0, 0x1a), // 30: div $t6, $t7 (positive dividend by zero)
    reg(0, 0, 10, 0, 0x10),
    reg(0, 0, 11, 0, 0x12),
    SYSCALL,
];

#[test]
fn multiplication_and_division_edges() {
    let done = same(MULTIPLY_DIVIDE);
    assert_eq!(done.first.unwrap().instructions, MULTIPLY_DIVIDE.len() as u64);
}

/// Shifts by immediate and register (including the rotates), EXT/INS, the
/// count instructions, the byte shuffles and MOVZ/MOVN.
const SHIFTS_BITFIELDS: &[u32] = &[
    imm(15, 0, 8, 0x8001u16 as i16),  // 0: lui $t0, 0x8001
    imm(13, 8, 8, 0x2345),  // 1: ori $t0, $t0, 0x2345
    imm(9, 0, 9, 3),        // 2: addiu $t1, $zero, 3 (the shift amounts)
    reg(0, 8, 10, 4, 0x00), // 3: sll $t2, $t0, 4
    reg(0, 8, 11, 4, 0x02), // 4: srl $t3, $t0, 4
    reg(0, 8, 12, 4, 0x03), // 5: sra $t4, $t0, 4
    reg(1, 8, 13, 7, 0x02), // 6: rotr $t5, $t0, 7 (rs odd)
    reg(9, 8, 14, 0, 0x04), // 7: sllv $t6, $t0, $t1
    reg(9, 8, 15, 0, 0x06), // 8: srlv $t7, $t0, $t1
    reg(9, 8, 16, 1, 0x06), // 9: rotrv $t8, $t0, $t1 (sa odd)
    reg(9, 8, 17, 0, 0x07), // 10: srav $t9, $t0, $t1
    special3(8, 16, 15, 0, 0),   // 11: ext $s0, $t0, 0, 15
    special3(8, 17, 31, 16, 4),  // 12: ins $s1, $t0, 16, 31
    reg(8, 0, 18, 0, 0x16),  // 13: clz $s2, $t0
    reg(8, 0, 19, 0, 0x17),  // 14: clo $s3, $t0
    special3(0, 8, 20, 2, 0x20),  // 15: rev16 $s4, $t0 (even sa)
    special3(0, 8, 21, 5, 0x20),  // 16: rev $s5, $t0 (odd sa)
    special3(0, 8, 24, 16, 0x20), // 17: sxtb $s6, $t0
    special3(0, 8, 25, 25, 0x20), // 18: sxth $s7, $t0
    special3(0, 8, 30, 20, 0x20), // 19: rbit $fp, $t0
    reg(8, 0, 17, 0, 0x0a),  // 20: movz $s1, $t0, $zero (moves)
    reg(0, 8, 17, 0, 0x0b),  // 21: movn $s1, $zero, $t0 (moves)
    SYSCALL,
];

#[test]
fn shifts_bitfields_and_moves() {
    let done = same(SHIFTS_BITFIELDS);
    assert_eq!(done.first.unwrap().instructions, SHIFTS_BITFIELDS.len() as u64);
}

/// Every branch shape: taken, not taken, likely with its slot annulled or
/// run, the register-immediate links, and jal/jr/jalr with their slots.
/// `$t2` counts the slots that ran; the two ANNULED words must not.
const BRANCHES: &[u32] = &[
    imm(9, 0, 8, 5),        // 0: addiu $t0, $zero, 5
    imm(9, 0, 9, 5),        // 1: addiu $t1, $zero, 5
    imm(9, 0, 13, 0),       // 2: addiu $t5, $zero, 0
    imm(9, 0, 10, 0),       // 3: addiu $t2, $zero, 0
    imm(4, 8, 9, 1),        // 4: beq (taken → 6), slot 5
    imm(9, 10, 10, 1),      // 5: slot: $t2 += 1
    imm(5, 8, 9, 1),        // 6: bne (not taken → 8), slot 7
    imm(9, 10, 10, 2),      // 7: slot: $t2 += 2
    imm(6, 0, 0, 1),        // 8: blez $zero (taken → 10), slot 9
    imm(9, 10, 10, 4),      // 9: slot: $t2 += 4
    imm(7, 0, 0, 1),        // 10: bgtz $zero (not taken → 12), slot 11
    imm(9, 10, 10, 8),      // 11: slot: $t2 += 8
    imm(1, 8, 1, 1),        // 12: bgez $t0 (taken → 14), slot 13
    imm(9, 10, 10, 16),     // 13: slot: $t2 += 16
    imm(20, 8, 9, 1),       // 14: beql (taken → 16), slot 15 runs
    imm(9, 10, 10, 32),     // 15: $t2 += 32
    imm(20, 8, 13, 1),      // 16: beql (not taken → 18), slot 17 ANNULED
    imm(9, 10, 10, 64),     // 17: ANNULED: $t2 must not gain 64
    imm(9, 10, 10, 1),      // 18: $t2 += 1
    imm(21, 8, 13, 1),      // 19: bnel $t0,$t5 (taken → 21), slot 20 runs
    imm(9, 10, 10, 128),    // 20: $t2 += 128
    imm(21, 8, 9, 1),       // 21: bnel (not taken → 23), slot 22 ANNULED
    imm(9, 10, 10, 256),    // 22: ANNULED: $t2 must not gain 256
    imm(9, 10, 10, 2),      // 23: $t2 += 2
    jump(true, ENTRY + 29 * 4), // 24: jal FUNCTION ($ra = 26), slot 25
    imm(9, 10, 10, 512),    // 25: $t2 += 512
    jump(false, ENTRY + 35 * 4), // 26: j END (after returning), slot 27
    imm(9, 10, 10, 4096),   // 27: $t2 += 4096
    imm(9, 10, 10, 999),    // 28: skipped by j
    imm(15, 0, 6, 0x0880),  // 29: FUNCTION: lui $t6, 0x0880
    imm(9, 6, 6, 38 * 4),   // 30: addiu $t6, $t6, 152 (jalr's target)
    imm(9, 10, 10, 8192),   // 31: $t2 += 8192
    reg(31, 0, 0, 0, 0x08), // 32: jr $ra (→ 26), slot 33
    imm(9, 10, 10, 16384),  // 33: $t2 += 16384
    imm(9, 10, 10, 7),      // 34: skipped by j
    imm(9, 10, 10, 0),      // 35: END: $t2 += 0
    reg(6, 0, 15, 0, 0x09), // 36: jalr $t7, $t6 (→ 38), slot 37
    imm(9, 10, 10, 1024),   // 37: $t2 += 1024
    SYSCALL,                // 38
];

#[test]
fn branches_and_delay_slots() {
    let done = same(BRANCHES);
    // Words 17, 22 (annulled slots), 28 and 34 (beyond the j) never run.
    assert_eq!(
        done.first.unwrap().instructions,
        (BRANCHES.len() - 4) as u64,
        "every other word runs exactly once"
    );
}

/// Loads and stores of every width, sign extension, negative offsets, the
/// unaligned-by-design LWL/SWR, LL/SC's reservation, and the FPU's own
/// load and store.
const LOADS_STORES: &[u32] = &[
    imm(15, 0, 4, 0x0881),  // 0: lui $a0, 0x0881 (DATA)
    imm(15, 0, 8, 0x1111),  // 1: lui $t0, 0x1111
    imm(13, 8, 8, 0x1111),  // 2: ori $t0, $t0, 0x1111
    imm(43, 4, 8, 0),       // 3: sw $t0, 0($a0)
    imm(9, 8, 8, 1),        // 4: addiu $t0, $t0, 1
    imm(43, 4, 8, 4),       // 5: sw $t0, 4($a0)
    imm(41, 4, 8, 8),       // 6: sh $t0, 8($a0)
    imm(40, 4, 8, 9),       // 7: sb $t0, 9($a0)
    imm(43, 4, 8, -4),      // 8: sw $t0, -4($a0)
    imm(35, 4, 9, 0),       // 9: lw $t1, 0($a0)
    imm(33, 4, 10, 4),      // 10: lh $t2, 4($a0)
    imm(37, 4, 11, 0),      // 11: lhu $t3, 0($a0)
    imm(32, 4, 12, 1),      // 12: lb $t4, 1($a0)
    imm(36, 4, 13, 1),      // 13: lbu $t5, 1($a0)
    imm(15, 0, 15, 0x8000u16 as i16), // 14: lui $t7, 0x8000
    imm(43, 4, 15, 12),     // 15: sw $t7, 12($a0)
    imm(32, 4, 16, 15),     // 16: lb $t8, 15($a0) (a sign-extending byte)
    imm(37, 4, 17, 14),     // 17: lhu $t9, 14($a0)
    imm(33, 4, 18, 14),     // 18: lh $s0, 14($a0)
    imm(48, 4, 8, 0),       // 19: ll $t0, 0($a0)
    imm(9, 8, 9, 1),        // 20: addiu $t1, $t0, 1
    imm(56, 4, 9, 0),       // 21: sc $t1, 0($a0)
    imm(34, 4, 10, 3),      // 22: lwl $t2, 3($a0)
    imm(42, 4, 9, 2),       // 23: swr $t1, 2($a0)
    cop1(2, 11, 0),         // 24: cfc1 $t3, fcr0 (the interpreter's)
    cop1(0, 11, 0),         // 25: mfc1 $t3, f0 (the fpu's)
    imm(49, 4, 3, 0),       // 26: lwc1 $f3, 0($a0)
    cop1(0, 12, 3),         // 27: mfc1 $s4, $f3
    imm(57, 4, 3, 16),      // 28: swc1 $f3, 16($a0)
    imm(35, 4, 21, 16),     // 29: lw $s5, 16($a0)
    SYSCALL,
];

#[test]
fn loads_stores_and_boundaries() {
    let done = same(LOADS_STORES);
    assert_eq!(done.first.unwrap().instructions, LOADS_STORES.len() as u64);
}

/// A store into the page its own code sits on: the version write-back must
/// stop the block and the recompiled words must run, exactly as the
/// interpreter reads them.
const SELF_MODIFYING: &[u32] = &[
    imm(15, 0, 8, 0x0108), // 0: lui $t0, 0x0108
    imm(13, 8, 8, 0x4821), // 1: ori $t0, $t0, 0x4821 (addu $t1, $t0, $t0)
    imm(15, 0, 1, 0x0880), // 2: lui $at, 0x0880
    imm(9, 1, 1, 32),      // 3: addiu $at, $at, 32 (word 8)
    imm(43, 1, 8, 0),      // 4: sw $t0, 0($at)
    imm(9, 0, 0, 0),       // 5: addiu $zero, $zero, 0 (nop)
    imm(9, 0, 0, 0),       // 6
    imm(9, 0, 0, 0),       // 7
    imm(9, 0, 0, 0),       // 8: overwritten with addu $t1, $t0, $t0
    imm(9, 0, 0, 0),       // 9
    SYSCALL,
];

#[test]
fn a_store_into_the_code_page_recompiles_the_words_it_overwrites() {
    let done = same(SELF_MODIFYING);
    assert_eq!(done.first.unwrap().instructions, SELF_MODIFYING.len() as u64);
    assert_eq!(done.registers[9], 0x0210_9042, "$t1 holds the overwritten word's result");
}

/// Arithmetic faults, misaligned accesses and a branch in a delay slot:
/// the JIT must stop on the interpreter's instruction with its count, its
/// pc and its error.
fn faults(word: u32, before: &[u32], expected: u64) {
    let mut words = before.to_vec();
    words.push(word);
    let done = same(&words);
    assert_eq!(
        done.first.as_ref().err(),
        done.second.as_ref().err(),
        "both runs fault the same way"
    );
    assert!(done.first.is_err(), "the program faults");
    assert_eq!(
        done.pc,
        ENTRY + 4 * (words.len() as u32 - 1),
        "pc stays on the faulting instruction"
    );
    assert_eq!(done.instructions, expected, "the faulting instruction does not count");
}

#[test]
fn a_misaligned_load_stops_on_its_own_instruction() {
    faults(
        imm(37, 4, 8, 1), // lhu $t0, 1($a0): misaligned
        &[imm(15, 0, 4, 0x0881)],
        1,
    );
}

#[test]
fn an_overflowing_add_stops_on_its_own_instruction() {
    faults(
        imm(8, 8, 9, 1), // addi $t1, $t0, 1 over 0x7fffffff
        &[imm(15, 0, 8, 0x7fff), imm(13, 8, 8, -1)],
        2,
    );
}

#[test]
fn an_overflow_in_a_delay_slot_leaves_the_branch_committed() {
    faults(
        imm(8, 8, 9, 1), // the slot faults; the branch before it has run
        &[
            imm(15, 0, 8, 0x7fff),
            imm(13, 8, 8, -1),
            imm(4, 0, 0, 1), // beq $zero, $zero (taken), slot below
        ],
        3,
    );
}

#[test]
fn a_misaligned_load_in_a_delay_slot_stops_there() {
    faults(
        imm(37, 4, 8, 1), // the slot faults
        &[imm(15, 0, 4, 0x0881), imm(4, 0, 0, 1)],
        2,
    );
}

#[test]
fn a_branch_in_a_delay_slot_is_the_interpreter_to_reject() {
    faults(
        imm(4, 0, 0, 1), // a second branch inside the slot
        &[imm(4, 0, 0, 1)],
        1,
    );
}

/// SYSCALL and BREAK where the interpreter counts them, including a
/// SYSCALL as a delay slot (the pair commits, then the stop).
#[test]
fn traps_stop_both_runs_at_the_same_instruction() {
    let syscall = same(&[imm(9, 0, 8, 5), SYSCALL]);
    assert_eq!(
        syscall.first,
        Ok(RunResult { instructions: 2, reason: psp::StopReason::Syscall { code: 0x42 } })
    );

    let in_slot = same(&[imm(4, 0, 0, 1), SYSCALL, imm(9, 0, 8, 5)]);
    assert_eq!(
        in_slot.first.unwrap(),
        RunResult { instructions: 2, reason: psp::StopReason::Syscall { code: 0x42 } }
    );

    let brk = same(&[imm(9, 0, 8, 5), BREAK]);
    assert_eq!(
        brk.first.unwrap(),
        RunResult { instructions: 2, reason: psp::StopReason::Break { code: 0x99 } }
    );
}

/// COP1 through the interpreter's own `Fpu`: arithmetic, the moves, the
/// load and store pair, and both senses of the condition branch.
const FPU: &[u32] = &[
    imm(15, 0, 4, 0x0881),  // 0: lui $a0, 0x0881
    imm(15, 0, 8, 0x3f80),  // 1: lui $t0, 0x3f80 (1.0f)
    cop1(4, 8, 0),          // 2: mtc1 $t0, f0
    imm(15, 0, 9, 0x4000),  // 3: lui $t1, 0x4000 (2.0f)
    cop1(4, 9, 1),          // 4: mtc1 $t1, f1
    cop1_r(1, 0, 2, 0x00),  // 5: add.s f2, f0, f1
    cop1(0, 10, 2),         // 6: mfc1 $t2, f2
    cop1_r(1, 2, 4, 0x01),  // 7: sub.s f4, f2, f1
    cop1_r(0, 0, 5, 0x02),  // 8: mul.s f5, f0, f0
    cop1_r(1, 2, 6, 0x03),  // 9: div.s f6, f2, f1
    cop1_r(0, 0, 7, 0x06),  // 10: mov.s f7, f0
    cop1_r(0, 0, 8, 0x07),  // 11: neg.s f8, f0
    imm(43, 4, 8, 0),       // 12: sw $t0, 0($a0)
    imm(49, 4, 9, 0),       // 13: lwc1 $f9, 0($a0)
    imm(57, 4, 9, 4),       // 14: swc1 $f9, 4($a0)
    imm(35, 4, 11, 4),      // 15: lw $t3, 4($a0)
    cop1_r(1, 0, 0, 0x3c),  // 16: c.lt.s f0, f1 (true)
    bc1(1, 1),              // 17: bc1t (taken → 19), slot 18 runs
    imm(9, 0, 12, 1),       // 18: addiu $t4, $zero, 1
    cop1_r(1, 0, 0, 0x32),  // 19: c.eq.s f0, f1 (false)
    bc1(0, 1),              // 20: bc1f (taken → 22), slot 21 runs
    imm(9, 12, 12, 2),      // 21: addiu $t4, $t4, 2
    bc1(1, 1),              // 22: bc1t (not taken → 24), slot 23 runs
    imm(9, 12, 12, 4),      // 23: addiu $t4, $t4, 4
    SYSCALL,                // 24
];

#[test]
fn fpu_arithmetic_and_condition_branches() {
    let done = same(FPU);
    assert_eq!(done.first.unwrap().instructions, FPU.len() as u64);
    assert_eq!(done.registers[12], 7, "all three condition-branch slots ran");
}

/// A block runs at most 64 instructions and stops at a page boundary; the
/// counts must be the interpreter's either way, in one run and the next.
#[test]
fn long_runs_and_page_boundaries_count_exactly() {
    let straight: Vec<u32> = (0..300).map(|i| imm(9, 8, 9, i % 1000)).collect();
    let done = same_at(ENTRY, &straight, 4096, 511);
    assert_eq!(
        done.first.unwrap().instructions,
        4096,
        "the budget is exact across blocks"
    );

    // The last word of one page and the first of the next: the block must
    // stop before crossing, and the interpreter's count must follow.
    let crossing = [imm(9, 0, 8, 1), imm(9, 8, 9, 1), imm(9, 9, 10, 1)];
    let done = same_at(0x0880_0ff8, &crossing, 6, 4);
    assert_eq!(
        done.first.unwrap().instructions,
        6,
        "the crossing costs no instructions"
    );
    if cfg!(target_arch = "arm") {
        let (_, _, blocks) = runs_at(0x0880_0ff8, &crossing, 6, 4);
        assert!(blocks >= 2, "the page split compiled into two blocks, got {blocks}");
    }
}
