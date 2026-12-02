use super::*;
use savestate::State;

// Sources and destinations (fullsnes' SRC and DST fields).
const NON: u32 = 0;
const ACC_A: u32 = 1;
const ACC_B: u32 = 2;
const DP: u32 = 4;
const RO: u32 = 6;
const SGN: u32 = 7;
const DR: u32 = 8;
const DST_DR: u32 = 6;
const DST_SR: u32 = 7;
const DST_K: u32 = 10;
const DST_KLR: u32 = 11;
const DST_L: u32 = 13;
const MEM: u32 = 15;
// ALU operations and P inputs.
const ADD: u32 = 5;
const SUB: u32 = 4;
const OR: u32 = 1;
const P_RAM: u32 = 0;
const P_IDB: u32 = 1;
const P_M: u32 = 2;

/// An ALU instruction: `src` to `dst`, with `op` on accumulator `acc` (0 A,
/// 1 B) and input `p`; no pointer changes.
fn alu(op: u32, p: u32, acc: u32, src: u32, dst: u32) -> u32 {
    p << 20 | op << 16 | acc << 15 | src << 4 | dst
}
fn mov(src: u32, dst: u32) -> u32 {
    alu(0, 0, 0, src, dst)
}
fn ld(value: u16, dst: u32) -> u32 {
    0xc0_0000 | u32::from(value) << 6 | dst
}
fn jp(brch: u32, target: u32) -> u32 {
    0x80_0000 | brch << 13 | target << 2
}
const JMP: u32 = 0x100;
const CALL: u32 = 0x140;
const JRQM: u32 = 0x0be;
const JNOVA0: u32 = 0x090;
const RT: u32 = 0x40_0000;

fn chip(code: &[u32], data: &[u16]) -> Upd7725 {
    let mut program = Box::new([jp(JMP, 0x7ff); 2048]);
    program[..code.len()].copy_from_slice(code);
    let mut rom = Box::new([0u16; 1024]);
    rom[..data.len()].copy_from_slice(data);
    Upd7725::new(program, rom, false)
}

/// Runs until the program has spent `cycles`.
fn run(dsp: &mut Upd7725, cycles: u64) {
    let target = dsp.clocks + cycles * 21_477_272 / CLOCK_HZ + 1;
    dsp.run_until(target);
}

/// The usual exchange: the program waits on RQM, takes a byte from DR,
/// doubles it and gives it back.
#[test]
fn a_byte_through_dr_doubled_with_rqm_handshakes() {
    let mut dsp = chip(
        &[
            ld(DRC, DST_SR),            // 8-bit DR
            ld(0x80, DST_DR),           // ready: RQM set
            jp(JRQM, 2),                // wait for the S-CPU to write
            mov(DR, ACC_A),             // A = DR, RQM set again
            alu(ADD, P_IDB, 0, ACC_A, NON), // A += A
            mov(ACC_A, DST_DR),
            jp(JRQM, 6),                // wait for it to be read
            jp(JMP, 2),
        ],
        &[],
    );
    run(&mut dsp, 10);
    assert_eq!(dsp.read_status() & 0x84, 0x84, "RQM and DRC");
    assert_eq!(dsp.read_data(), 0x80);
    for value in [21u8, 100, 200] {
        dsp.write_data(value);
        assert_eq!(dsp.read_status() & 0x80, 0, "RQM clear until the program takes it");
        run(&mut dsp, 10);
        assert_eq!(dsp.read_status() & 0x80, 0x80);
        assert_eq!(dsp.read_data(), value.wrapping_mul(2));
    }
}

/// In 16-bit mode DR goes low byte first; DRS shows the half, RQM clears
/// after both.
#[test]
fn a_word_through_dr_in_two_halves() {
    let mut dsp = chip(&[ld(0x1234, DST_DR), jp(JRQM, 1), mov(DR, ACC_B), jp(JRQM, 3), mov(DR, ACC_B), jp(JMP, 5)], &[]);
    run(&mut dsp, 4);
    assert_eq!(dsp.read_data(), 0x34);
    assert_eq!(dsp.read_status() & 0x90, 0x90, "RQM, and DRS for the second half");
    assert_eq!(dsp.read_data(), 0x12);
    assert_eq!(dsp.read_status() & 0x90, 0);
    dsp.write_data(0xcd);
    dsp.write_data(0xab);
    run(&mut dsp, 4);
    assert_eq!(dsp.b, 0xabcd);
}

/// K×L×2 after each instruction: M the upper word, N the lower; the
/// saturation idiom adds with OV0 and loads SGN when it overflowed.
#[test]
fn product_overflow_and_saturation() {
    let mut dsp = chip(
        &[
            ld(0x4000, DST_K),
            ld(0xc000, DST_L), // 0.5 × -0.5 in Q15
            alu(ADD, P_M, 0, NON, NON),  // A = M
            mov(ACC_A, MEM),
            ld(0x7000, ACC_A),
            alu(ADD, P_IDB, 0, ACC_A, NON), // 7000h + 7000h overflows
            jp(JNOVA0, 8),
            mov(SGN, ACC_A), // 7FFFh
            jp(JMP, 8),
        ],
        &[],
    );
    run(&mut dsp, 3);
    assert_eq!((dsp.m, dsp.n), (0xe000, 0));
    run(&mut dsp, 20);
    assert_eq!(dsp.ram[0], 0xe000);
    assert_eq!(dsp.a, 0x7fff);
    assert_eq!(dsp.flags[0] & (OV0 | OV1 | S1 | S0), OV0 | OV1 | S1 | S0);
}

/// CALL pushes, RT on an ALU instruction returns after it; RAM through DP,
/// the data ROM through RP, KLR loads both multiplier inputs.
#[test]
fn calls_returns_pointers_and_data_rom() {
    let mut dsp = chip(
        &[
            ld(0x21, DP),
            ld(2, 5), // RP = 2
            jp(CALL, 6),
            mov(ACC_A, MEM),             // after the return: RAM[22h] = A
            alu(OR, P_RAM, 1, NON, NON), // B |= RAM[22h]
            jp(JMP, 5),
            mov(RO, DST_KLR) | 0x100,    // K = ROM[2], L = ROM[2]; RP down to 1
            alu(ADD, P_IDB, 0, RO, NON) | RT | 1 << 13, // A += ROM[1], DP up, return
        ],
        &[0, 5, 7],
    );
    run(&mut dsp, 20);
    assert_eq!((dsp.k, dsp.l), (7, 7));
    assert_eq!(dsp.rp, 1);
    assert_eq!(dsp.a, 5);
    assert_eq!(dsp.dp, 0x22, "DPINC on the returning instruction");
    assert_eq!(dsp.ram[0x22], 5);
    assert_eq!(dsp.b, 5);
}

#[test]
fn subtract_borrow_and_logic_flags() {
    let mut dsp = chip(&[], &[]);
    (dsp.a, dsp.trb) = (1, 1);
    dsp.alu(alu(SUB, P_IDB, 0, NON, NON)); // A - TRB
    assert_eq!(dsp.a, 0);
    assert_eq!(dsp.flags[0] & (Z | C), Z);
    dsp.alu(alu(SUB, P_IDB, 0, NON, NON));
    assert_eq!(dsp.a, 0xffff);
    assert_eq!(dsp.flags[0] & (C | S0 | S1 | OV0), C | S0, "a borrow, no overflow: S1 kept");
    dsp.alu(alu(OR, P_IDB, 0, NON, NON));
    assert_eq!(dsp.flags[0] & (C | S0 | S1), S0 | S1, "logic clears C and copies the sign to S1");
    dsp.b = 0x8001;
    dsp.flags[0] |= C;
    dsp.alu(alu(12, P_IDB, 1, NON, NON)); // B = B << 1 | A's carry
    assert_eq!(dsp.b, 0x0003);
    assert_eq!(dsp.flags[1] & C, C, "bit 15 out");
}

/// The three dump layouts give the same program and data.
#[test]
fn firmware_in_every_dump_layout() {
    let opcodes = [jp(JRQM, 0), 0x12_3456, 0xab_cdef];
    let words = [0x1122u16, 0xfedc];
    let mut le = vec![0u8; 8192];
    let mut be = vec![0u8; 8192];
    let mut oldest = vec![0xffu8; 10240];
    for (i, op) in opcodes.iter().enumerate() {
        le[i * 3..i * 3 + 3].copy_from_slice(&op.to_le_bytes()[..3]);
        be[i * 3..i * 3 + 3].copy_from_slice(&op.to_be_bytes()[1..]);
        oldest[i * 4..i * 4 + 3].copy_from_slice(&op.to_be_bytes()[1..]);
    }
    for (i, w) in words.iter().enumerate() {
        le[6144 + i * 2..6146 + i * 2].copy_from_slice(&w.to_le_bytes());
        be[6144 + i * 2..6146 + i * 2].copy_from_slice(&w.to_be_bytes());
        oldest[8192 + i * 2..8194 + i * 2].copy_from_slice(&w.to_be_bytes());
    }
    for image in [&le, &be, &oldest] {
        let (program, data) = parse_firmware(image).unwrap();
        assert_eq!(&program[..3], &opcodes);
        assert_eq!(&data[..2], &words);
    }
    assert!(parse_firmware(&[0; 100]).is_none());
}

/// A program waiting on RQM costs nothing however long the wait; a state
/// saved then resumes the same.
#[test]
fn waits_pass_at_once_and_states_resume() {
    let mut dsp = chip(&[ld(0x55, DST_DR), jp(JRQM, 1), mov(DR, ACC_A), jp(JMP, 3)], &[]);
    dsp.run_until(21_477_272 * 3600);
    assert!(dsp.cycles >= 7_600_000 * 3600 - 1);
    assert_eq!(dsp.pc, 1);
    let mut state = Vec::new();
    dsp.save(&mut state);
    let mut resumed = chip(&[ld(0x55, DST_DR), jp(JRQM, 1), mov(DR, ACC_A), jp(JMP, 3)], &[]);
    resumed.load(&mut state.as_slice()).unwrap();
    assert!(resumed.valid_state());
    for d in [&mut dsp, &mut resumed] {
        d.write_data(0x77);
        d.write_data(0x01);
        d.run_until(21_477_272 * 3600 + 100);
    }
    assert_eq!((dsp.a, resumed.a), (0x0177, 0x0177));
}
