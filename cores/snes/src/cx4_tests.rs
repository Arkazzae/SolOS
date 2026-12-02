use super::*;
use savestate::State;

/// A ROM whose first bytes are the program's 16-bit words, little-endian.
fn rom_with(program: &[u16]) -> Vec<u8> {
    let mut rom = vec![0; 0x8000];
    for (i, word) in program.iter().enumerate() {
        rom[2 * i..2 * i + 2].copy_from_slice(&word.to_le_bytes());
    }
    rom
}

/// The program base at 00:8000 (ROM byte 0), page `pb` preloaded into cache
/// page 0 (7F48, as the games do), started at `pc`. Without the preload the
/// first page lands in cache page 1, the one the program cannot go on from.
fn start(cx4: &mut Cx4, pb: u16, pc: u8) {
    for (port, value) in [(0x7f49, 0x00), (0x7f4a, 0x80), (0x7f4b, 0x00), (0x7f4d, pb as u8), (0x7f4e, (pb >> 8) as u8)] {
        cx4.write_cpu(port, value);
    }
    cx4.write_cpu(0x7f48, 0);
    cx4.write_cpu(0x7f4f, pc);
}

fn run(program: &[u16]) -> (Cx4, Vec<u8>) {
    let rom = rom_with(program);
    let mut cx4 = Cx4::new(false);
    start(&mut cx4, 0, 0);
    cx4.run_until(10_000_000, &rom);
    assert!(cx4.halt && !cx4.busy(), "the program halts");
    (cx4, rom)
}

const HALT: u16 = 0xfc00;
const fn ld_a(imm: u16) -> u16 {
    0x6400 | imm
}
const fn ld_a_reg(reg: u16) -> u16 {
    0x6000 | reg
}
const fn st(reg: u16) -> u16 {
    0xe000 | reg
}
const R: u16 = 0x60;

/// The six tables, from fullsnes' formulas; the whole table equals the dump
/// bsnes embeds (checked outside the repository, 2026-11-02).
#[test]
fn data_rom_tables_from_their_formulas() {
    let t = data_rom();
    for (index, value) in [
        (0x000, 0xff_ffff),
        (0x001, 0x80_0000),
        (0x003, 0x2a_aaaa),
        (0x100, 0),
        (0x102, 0x16_a09e),
        (0x1ff, 0xff_7fdf),
        (0x201, 0x0_3243a),
        (0x27f, 0xff_fb10),
        (0x2ff, 0x75_ceb4),
        (0x340, 0x01_0000),
        (0x37f, 0x51_7bb5),
        (0x380, 0xff_ffff),
        (0x3ff, 0x0_3243a),
    ] {
        assert_eq!(t[index], value, "entry {index:03x}");
    }
    let hash = t.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &v| (h ^ u64::from(v)).wrapping_mul(0x100_0000_01b3));
    assert_eq!(hash, DATA_ROM_HASH);
}
const DATA_ROM_HASH: u64 = 341_365_724_551_685_344;

#[test]
fn alu_flags_shifts_and_signed_multiply() {
    let (cx4, _) = run(&[
        ld_a(0xff),
        0xdc00 | 16, // SHL A,16
        st(R),
        ld_a(1),
        0x9400 | 2, // SUB A,2: borrow
        st(R + 1),
        ld_a(3),
        0x9c00 | 0xff, // MUL 255
        0x0000,
        ld_a_reg(0x02),
        st(R + 2),
        ld_a(0xff),
        0x5900, // SXB
        0x9c00 | 2, // MUL 2: -2
        0x0000,
        ld_a_reg(0x01),
        st(R + 3),
        ld_a_reg(0x02),
        st(R + 4),
        ld_a(0x80),
        0x8400 | 0x200 | 0x7f, // ADD A<<8,7Fh: 807Fh
        0xcc00 | 4,            // ASR A,4: 0807h
        st(R + 5),
        ld_a(0xff),
        0xdc00 | 16, // FF0000h
        0xcc00 | 20, // ASR A,20: FFFFFFh
        st(R + 6),
        ld_a(0x81),
        0xd400 | 1, // ROR A,1: 800040h
        st(R + 7),
        ld_a(0x0f),
        0xa400 | 0xf0, // XNOR A,F0h: FFFF00h
        st(R + 8),
        HALT,
    ]);
    assert_eq!(&cx4.gpr[..9], &[0xff_0000, 0xff_ffff, 765, 0xff_ffff, 0xff_fffe, 0x807, 0xff_ffff, 0x80_0040, 0xff_ff00]);
}

#[test]
fn add_and_compare_flags() {
    let mut cx4 = Cx4::new(false);
    assert_eq!(cx4.add(0x7f_ffff, 1), 0x80_0000);
    assert!(cx4.v && cx4.n && !cx4.c && !cx4.z);
    assert_eq!(cx4.add(0xff_ffff, 1), 0);
    assert!(cx4.c && cx4.z && !cx4.n);
    cx4.sub(5, 5);
    assert!(cx4.c && cx4.z, "no borrow sets carry");
    cx4.sub(4, 5);
    assert!(!cx4.c && cx4.n);
}

#[test]
fn skips_jumps_calls_and_the_second_cache_page() {
    let mut program = vec![0u16; 300];
    let code = [
        ld_a(0),
        0x5400,     // CMP A,0: Z
        0x2601,     // SKIP when Z is 1
        ld_a(5),    // skipped
        st(R),      // R0 = 0
        0x2600,     // SKIP when Z is 0: not taken
        ld_a(7),
        st(R + 1),  // R1 = 7
        0x2800 | 0x20, // JSR 20h
        st(R + 3),  // R3 = 9 after the return
        0x6700 | 1, // LD P,1
        0x0800 | 0xff, // JMP FFh: the page's last word
    ];
    program[..code.len()].copy_from_slice(&code);
    program[0x20..0x23].copy_from_slice(&[ld_a(9), st(R + 2), 0x3c00]); // R2 = 9, RTS
    program[0xff] = 0x0000; // then the word after the page: page 1 at bank P
    program[0x100..0x103].copy_from_slice(&[ld_a(0x42), st(R + 4), HALT]);
    let (cx4, _) = run(&program);
    assert_eq!(&cx4.gpr[..5], &[0, 7, 9, 9, 0x42]);
}

#[test]
fn data_rom_bus_read_and_data_ram() {
    let mut cx4 = Cx4::new(false);
    cx4.write_cpu(0x6005, 0xab);
    let rom = rom_with(&[
        0x7400 | 0x103, // RDROM 103h
        ld_a_reg(0x08),
        st(R),
        ld_a(0x80),
        0xdc00 | 8,     // SHL A,8
        0xbc00 | 5,     // OR A,5: 008005h
        st(0x13),       // MAR
        ld_a_reg(0x2e), // a read of ROM at MAR
        0x1c00,         // WAIT
        ld_a_reg(0x03), // MDR
        st(R + 1),
        0xf800,         // CLEAR: DPR 0
        0x6c00 | 5,     // RDRAM byte 0,[DPR+5]
        ld_a_reg(0x0c),
        st(R + 2),
        0xec00 | 6,     // WRRAM byte 0,[DPR+6]
        HALT,
    ]);
    start(&mut cx4, 0, 0);
    cx4.run_until(10_000_000, &rom);
    assert_eq!(cx4.gpr[0], data_rom()[0x103]);
    assert_eq!(cx4.gpr[1], u32::from(rom[5]));
    assert_eq!(cx4.gpr[2], 0xab);
    assert_eq!(cx4.read_cpu(0x807006, &rom), Some(0xab), "data RAM mirror at 7000");
}

#[test]
fn dma_irq_and_vectors_while_busy() {
    let mut rom = rom_with(&[HALT]);
    rom[0x7fea] = 0x34;
    for (i, byte) in rom[0x100..0x110].iter_mut().enumerate() {
        *byte = i as u8 * 3;
    }
    let mut cx4 = Cx4::new(false);
    cx4.write_cpu(0x7f6a, 0x12);
    // DMA from 00:8100, 16 bytes, to 6020.
    for (port, value) in [(0x7f40, 0x00), (0x7f41, 0x81), (0x7f42, 0x00), (0x7f43, 16), (0x7f44, 0), (0x7f45, 0x20), (0x7f46, 0x60)] {
        cx4.write_cpu(port, value);
    }
    cx4.write_cpu(0x7f47, 0);
    assert_eq!(cx4.read_cpu(0x00ffea, &rom), Some(0x12), "the vector from 7F6A while busy");
    assert_eq!(cx4.read_cpu(0x008100, &rom), None, "other ROM reads are open bus");
    cx4.run_until(1_000_000, &rom);
    assert_eq!(cx4.read_cpu(0x00ffea, &rom), Some(0x34));
    let copied: Vec<u8> = (0..16).map(|i| cx4.read_cpu(0x6020 + i, &rom).unwrap()).collect();
    assert_eq!(copied, rom[0x100..0x110]);
    // A halt raises the IRQ while unmasked; 7F5E clears the flag, 7F51 the line.
    cx4.write_cpu(0x7f51, 0);
    start(&mut cx4, 0, 0);
    cx4.run_until(2_000_000, &rom);
    assert!(cx4.irq());
    assert_eq!(cx4.read_cpu(0x7f5e, &rom).unwrap() & 2, 2);
    cx4.write_cpu(0x7f5e, 0);
    assert!(cx4.irq() && cx4.read_cpu(0x7f5e, &rom).unwrap() & 2 == 0);
    cx4.write_cpu(0x7f51, 1);
    assert!(!cx4.irq());
}

#[test]
fn a_state_resumes_mid_program() {
    let program: Vec<u16> = (0..200).map(|i| if i % 2 == 0 { 0x8400 | 1 } else { 0x0000 }).chain([st(R), HALT]).collect();
    let rom = rom_with(&program);
    let mut cx4 = Cx4::new(false);
    start(&mut cx4, 0, 0);
    cx4.run_until(2350, &rom);
    assert!(!cx4.halt);
    let mut state = Vec::new();
    cx4.save(&mut state);
    let mut resumed = Cx4::new(false);
    resumed.load(&mut state.as_slice()).unwrap();
    assert!(resumed.valid_state());
    cx4.run_until(1_000_000, &rom);
    resumed.run_until(1_000_000, &rom);
    assert_eq!(cx4.gpr[0], 100);
    assert_eq!(resumed.gpr[0], 100);
    assert_eq!((resumed.clocks, resumed.cycles), (cx4.clocks, cx4.cycles));
}

/// Cycles at a master clock, moved in steps small and large: exactly the
/// ceiling of target × 20 MHz / master clock, for any session length.
#[test]
fn cycles_follow_the_master_clock_over_long_sessions() {
    for pal in [false, true] {
        let mut cx4 = Cx4::new(pal);
        let hz = u128::from(cx4.master_hz);
        let mut target = 0u64;
        let mut seed = 0x1234_5678u32;
        for n in 0..20_000 {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            target += match n % 4 {
                0 => u64::from(seed % 200),
                1 => 200 + u64::from(seed % 2),
                2 => u64::from(seed % 400_000),
                _ => u64::from(seed) * 1000,
            };
            let exact = (u128::from(target) * 20_000_000).div_ceil(hz) as u64;
            assert_eq!(cx4.cycle_at(target), exact, "PAL {pal}, master clock {target}");
        }
    }
}

/// The CPU's ROM pages read as the decoder does, at every page and around
/// each page's ends, for a 1.5 MiB ROM.
#[test]
fn rom_pages_match_the_decoder() {
    let rom: Vec<u8> = (0..0x18_0000u32).map(|i| (i ^ i >> 8 ^ i >> 16) as u8).collect();
    let mut cx4 = Cx4::new(false);
    cx4.map_pages(rom.len());
    for page in 0..2048u32 {
        for offset in [0, 1, 0x7ff, 0x1000, 0x1fff] {
            let addr = page << 13 | offset;
            assert_eq!(cx4.read_cpu(addr, &rom), cx4.read_cpu_decoded(addr, &rom), "{addr:06x}");
        }
    }
}
