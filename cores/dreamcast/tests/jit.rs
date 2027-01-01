//! The recompiler's translator, on any host: what it makes cannot run here, but it can be made for every opcode
//! without tripping the assembler's checks, and the blocks have the shape the dispatcher relies on.

use dreamcast::jit::compile::{Helpers, Offsets, LIMIT, translate};

const BASE: u32 = 0x8C01_0000;

fn helpers() -> Helpers {
    Helpers { read: 0x1000, write: 0x2000, pref: 0x3000, interp: 0x4000, fpu: 0x6000, slot: 0x7000, delay: 0x5000 }
}

/// A guest memory that holds `words` from BASE and nops after them; a read anywhere else in RAM gives a constant.
fn reader(words: Vec<u16>) -> impl Fn(u32) -> Option<u16> {
    move |a| {
        if !dreamcast::jit::compile::is_ram(a) {
            return None;
        }
        let i = (a.wrapping_sub(BASE) / 2) as usize;
        Some(words.get(i).copied().unwrap_or(0x0009))
    }
}

#[test]
fn every_opcode_translates_without_a_panic() {
    let (o, h) = (Offsets::new(), helpers());
    let mut made = 0;
    for op in 0..=0xFFFFu32 {
        let mem = reader(vec![op as u16, 0x0009, 0x0009, 0x0009]);
        if let Some(block) = translate(BASE, &mem, &o, &h) {
            made += 1;
            assert!(block.length >= 1 && block.length <= LIMIT, "{op:04x}: {} instructions", block.length);
            assert!(!block.ranges.is_empty());
            assert!(block.words.len() > 8, "{op:04x}: a prologue and an end at least");
        }
    }
    // Most of the opcode space is something: the ones that are left to the interpreter at the start of a block are few.
    assert!(made > 40_000, "{made} blocks");
}

#[test]
fn a_straight_run_of_nops_is_cut_at_the_limit() {
    let (o, h) = (Offsets::new(), helpers());
    let mem = reader(vec![0x0009; 100]);
    let block = translate(BASE, &mem, &o, &h).unwrap();
    assert_eq!(block.length, LIMIT);
}

#[test]
fn a_delayed_branch_takes_its_slot_and_ends_the_block() {
    let (o, h) = (Offsets::new(), helpers());
    // mov #1,r0 ; bra +4 ; add #1,r0 ; nop...
    let mem = reader(vec![0xE001, 0xA002, 0x7001, 0x0009]);
    let block = translate(BASE, &mem, &o, &h).unwrap();
    assert_eq!(block.length, 3, "the move, the branch and the slot");
    // BT and BF have no slot.
    let mem = reader(vec![0xE001, 0x8900, 0x7001]);
    assert_eq!(translate(BASE, &mem, &o, &h).unwrap().length, 2);
}

#[test]
fn what_the_interpreter_must_do_first_leaves_no_block() {
    let (o, h) = (Offsets::new(), helpers());
    for op in [0x002Bu16, 0x001B, 0xC310, 0x400E] {
        let mem = reader(vec![op, 0x0009]);
        assert!(translate(BASE, &mem, &o, &h).is_none(), "{op:04x}");
    }
    // Outside main RAM there is nothing to read.
    assert!(translate(0x0000_1000, &reader(vec![]), &o, &h).is_none());
}

#[test]
fn a_constant_load_reads_the_pool_when_it_runs_and_the_block_does_not_depend_on_it() {
    let (o, h) = (Offsets::new(), helpers());
    // mov.l @(disp,PC),r1 at BASE: the pool word is at (BASE & !3) + 4 + 4 * 2.
    let mem = reader(vec![0xD102, 0x000B, 0x0009]);
    let block = translate(BASE, &mem, &o, &h).unwrap();
    let pool = (BASE & 0x00FF_FFFF) + 4 + 8;
    assert!(!block.ranges.iter().any(|&(s, e)| s <= pool && pool < e), "{:x?}", block.ranges);
}

#[test]
fn the_block_from_a_fuzz_program_ends_at_its_branch() {
    let (o, h) = (Offsets::new(), helpers());
    let mut words: Vec<u16> = vec![0x2b12, 0xe010, 0x0fac, 0xc85d, 0x0018, 0x4f29, 0x4822, 0x37f5, 0xfe61, 0x72f6, 0x2925, 0x2a34, 0x248c, 0x0212, 0x80ac, 0x4817, 0x360c, 0x349d, 0x37cd, 0xc100, 0x8f00, 0x030a, 0xd409, 0x3fec, 0x369f, 0x316a, 0xaffe, 0x0009];
    words.resize(64, 0);
    let mem = reader(words);
    let block = translate(BASE + 0x2c, &mem, &o, &h).unwrap();
    assert_eq!(block.length, 6, "d409 3fec 369f 316a, then the branch and its slot");
}
