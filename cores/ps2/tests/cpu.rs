use ps2::cpu::{Cpu, CpuError, StepOutcome};
use ps2::memory::Memory;

const START: u32 = 0x0010_0000;

fn r(rs: u32, rt: u32, rd: u32, sh: u32, fun: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | sh << 6 | fun
}

fn i(op: u32, rs: u32, rt: u32, imm: i16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(imm as u16)
}

fn machine(code: &[u32]) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    for (index, word) in code.iter().enumerate() {
        memory.write_u32(START + index as u32 * 4, *word).unwrap();
    }
    (Cpu::new(START), memory)
}

fn sx(v: u32) -> u128 {
    u128::from(v as i32 as i64 as u64)
}

#[test]
fn word_results_sign_extend_to_64_but_preserve_upper_half() {
    let upper = 0x0123_4567_89ab_cdef_u128 << 64;
    let (mut cpu, mut memory) = machine(&[
        i(15, 0, 1, -32768),
        i(9, 1, 1, -1),
        r(1, 2, 3, 0, 0x21),
        r(0, 2, 4, 0, 2),
    ]);
    cpu.r[1] = upper;
    cpu.r[2] = u128::from(u32::MAX);
    cpu.r[3] = upper;
    cpu.r[4] = upper;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], upper | sx(0x8000_0000));
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], upper | sx(0x7fff_ffff));
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], upper | sx(0x7fff_fffe));
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[4], upper | sx(u32::MAX));
}

#[test]
fn doubleword_operations_and_comparisons_use_low_64_bits() {
    let (mut cpu, mut memory) = machine(&[
        r(1, 2, 3, 0, 0x2d),
        r(1, 2, 4, 0, 0x2a),
        r(1, 2, 5, 0, 0x2b),
        i(11, 2, 6, -1),
        r(0, 2, 7, 1, 0x3c),
    ]);
    cpu.r[1] = u64::MAX as u128;
    cpu.r[2] = 1;
    cpu.r[3] = 5 << 64;
    for _ in 0..5 {
        cpu.step(&mut memory).unwrap();
    }
    assert_eq!(cpu.r[3], 5 << 64);
    assert_eq!((cpu.r[4], cpu.r[5], cpu.r[6]), (1, 0, 1));
    assert_eq!(cpu.r[7], 1 << 33);
}

#[test]
fn taken_branch_and_normal_untaken_branch_both_execute_delay_slot() {
    for equal in [true, false] {
        let (mut cpu, mut memory) = machine(&[
            i(4, 1, 2, 2),
            i(9, 0, 3, 11),
            i(9, 0, 4, 22),
            i(9, 0, 5, 33),
        ]);
        cpu.r[1] = 17;
        cpu.r[2] = if equal { 17 } else { 18 };
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.pc, START + 4);
        assert!(cpu.in_delay_slot());
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.r[3], 11);
        assert_eq!(cpu.pc, START + if equal { 12 } else { 8 });
        assert!(!cpu.in_delay_slot());
    }
}

#[test]
fn likely_untaken_annuls_faulting_delay_slot() {
    let (mut cpu, mut memory) = machine(&[i(20, 0, 1, 2), u32::MAX, i(9, 0, 2, 9)]);
    cpu.r[1] = 1;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.pc, START + 8);
    assert!(!cpu.in_delay_slot());
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[2], 9);
}

#[test]
fn link_uses_old_source_when_jalr_destination_aliases_it_and_rd_zero_discards_link() {
    for dest in [0, 1] {
        let (mut cpu, mut memory) = machine(&[r(1, 0, dest, 0, 9), 0]);
        cpu.r[1] = u128::from(START + 0x100);
        cpu.r[31] = 123;
        cpu.step(&mut memory).unwrap();
        assert_eq!(
            cpu.r[1],
            u128::from(START + if dest == 0 { 0x100 } else { 8 })
        );
        assert_eq!(cpu.r[0], 0);
        assert_eq!(cpu.r[31], 123);
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.pc, START + 0x100);
    }
}

#[test]
fn regimm_link_is_written_even_if_condition_is_false() {
    let (mut cpu, mut memory) = machine(&[i(1, 0, 16, 5), 0]); // BLTZAL $zero
    cpu.r[31] = 7 << 64;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[31], (7 << 64) | u128::from(START + 8));
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.pc, START + 8);
}

#[test]
fn faults_preserve_destination_and_pending_branch() {
    let (mut cpu, mut memory) = machine(&[i(4, 0, 0, 4), i(35, 1, 2, 0)]);
    cpu.r[1] = 0x123; // Misaligned LW.
    cpu.r[2] = 0xfeed;
    cpu.step(&mut memory).unwrap();
    let before = cpu.clone();
    assert!(matches!(cpu.step(&mut memory), Err(CpuError::Memory(_))));
    assert_eq!(cpu, before);
    cpu.r[1] = 0x200;
    memory.write_u32(0x200, 0xdead_beef).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.pc, START + 20);
    assert_eq!(cpu.r[2], sx(0xdead_beef));
}

#[test]
fn overflow_and_nested_branch_leave_state_on_fault() {
    let (mut cpu, mut memory) = machine(&[r(1, 2, 3, 0, 0x20)]);
    cpu.r[1] = i32::MAX as u128;
    cpu.r[2] = 1;
    cpu.r[3] = 0xfedc;
    let before = cpu.clone();
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::ArithmeticOverflow { pc: START })
    );
    assert_eq!(cpu, before);
    memory.write_u32(START, i(4, 0, 0, 1)).unwrap();
    memory.write_u32(START + 4, i(4, 0, 0, 2)).unwrap();
    cpu.step(&mut memory).unwrap();
    let before = cpu.clone();
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::BranchInDelaySlot { pc: START + 4 })
    );
    assert_eq!(cpu, before);
}

#[test]
fn quadword_load_store_silently_align_and_transfer_upper_half() {
    let (mut cpu, mut memory) = machine(&[i(31, 1, 2, 7), i(30, 1, 3, 15), i(55, 1, 3, 8)]);
    cpu.r[1] = 0x100;
    let full = 0xfedc_ba98_7654_3210_0123_4567_89ab_cdef;
    cpu.r[2] = full;
    cpu.step(&mut memory).unwrap();
    assert_eq!(memory.read_u128(0x100).unwrap(), full);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], full);
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        cpu.r[3],
        (full & (u128::from(u64::MAX) << 64)) | (full >> 64)
    );
}

#[test]
fn word_and_doubleword_merge_load_store_pairs_cover_all_alignments() {
    for offset in 0..8u32 {
        let (mut cpu, mut memory) = machine(&[
            i(34, 1, 2, 3),
            i(38, 1, 2, 0), // LWL/LWR
            i(42, 3, 2, 3),
            i(46, 3, 2, 0), // SWL/SWR
            i(26, 1, 4, 7),
            i(27, 1, 4, 0), // LDL/LDR
            i(44, 3, 4, 7),
            i(45, 3, 4, 0), // SDL/SDR
        ]);
        let bytes: Vec<u8> = (0..24).map(|n| 0x80 + n).collect();
        memory.load(0x100, &bytes).unwrap();
        memory.load(0x200, &[0xcc; 24]).unwrap();
        cpu.r[1] = u128::from(0x100 + offset);
        cpu.r[3] = u128::from(0x200 + offset);
        cpu.r[2] = 0x7777_0000_1234_5678;
        cpu.r[4] = 0xdead_beef;
        for _ in 0..4 {
            cpu.step(&mut memory).unwrap();
        }
        let word = u32::from_le_bytes(
            bytes[offset as usize..offset as usize + 4]
                .try_into()
                .unwrap(),
        );
        assert_eq!(cpu.r[2], sx(word));
        for n in 0..24u32 {
            let expected = if (offset..offset + 4).contains(&n) {
                bytes[n as usize]
            } else {
                0xcc
            };
            assert_eq!(
                memory.read_u8(0x200 + n).unwrap(),
                expected,
                "offset {offset}, byte {n}"
            );
        }
        for _ in 0..4 {
            cpu.step(&mut memory).unwrap();
        }
        let doubleword = u64::from_le_bytes(
            bytes[offset as usize..offset as usize + 8]
                .try_into()
                .unwrap(),
        );
        assert_eq!(cpu.r[4], u128::from(doubleword));
        for n in 0..24u32 {
            let expected = if (offset..offset + 8).contains(&n) {
                bytes[n as usize]
            } else {
                0xcc
            };
            assert_eq!(
                memory.read_u8(0x200 + n).unwrap(),
                expected,
                "offset {offset}, byte {n}"
            );
        }
    }
}

#[test]
fn multiply_has_optional_destination_and_two_independent_hilo_banks() {
    let (mut cpu, mut memory) = machine(&[
        r(1, 2, 3, 0, 0x19),            // MULTU
        (28 << 26) | r(1, 2, 4, 0, 25), // MULTU1
        (28 << 26) | r(1, 2, 5, 0, 32), // MADD1
    ]);
    cpu.r[1] = u128::from(u32::MAX);
    cpu.r[2] = 2;
    cpu.r[3] = 0x55 << 64;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.lo, sx(0xffff_fffe));
    assert_eq!(cpu.hi, 1);
    assert_eq!(cpu.r[3], (0x55 << 64) | sx(0xffff_fffe));
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.lo >> 64, sx(0xffff_fffe));
    assert_eq!(cpu.hi >> 64, 1);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.lo >> 64, sx(0xffff_fffc));
    assert_eq!(cpu.hi >> 64, 1);
    assert_eq!(cpu.r[5], sx(0xffff_fffc));
    assert_eq!(cpu.lo as u64, 0xffff_ffff_ffff_fffe);
}

#[test]
fn division_handles_zero_and_signed_overflow_without_host_panics() {
    for (a, b, unsigned, q, rem) in [
        (0x8000_0000u32, u32::MAX, false, 0x8000_0000, 0),
        (0xffff_fff9, 3, false, 0xffff_fffe, u32::MAX),
        (0xffff_fff9, 0, false, 1, 0xffff_fff9),
        (7, 0, false, u32::MAX, 7),
        (0xffff_ffff, 1, true, u32::MAX, 0),
        (0xffff_ffff, 0, true, u32::MAX, u32::MAX),
    ] {
        for bank in 0..=1 {
            let code = r(1, 2, 0, 0, 26 + u32::from(unsigned)) | ((bank * 28) << 26);
            let (mut cpu, mut memory) = machine(&[code]);
            cpu.r[1] = u128::from(a);
            cpu.r[2] = u128::from(b);
            cpu.step(&mut memory).unwrap();
            assert_eq!((cpu.lo >> (bank * 64)) as u64, sx(q) as u64);
            assert_eq!((cpu.hi >> (bank * 64)) as u64, sx(rem) as u64);
        }
    }
}

#[test]
fn conditional_move_checks_64_bits_and_preserves_upper_destination() {
    let (mut cpu, mut memory) = machine(&[r(1, 2, 3, 0, 10), r(1, 2, 3, 0, 11)]);
    cpu.r[1] = (0xabcdef << 64) | 1234;
    cpu.r[2] = 1 << 32;
    cpu.r[3] = (0x8888 << 64) | 5678;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], (0x8888 << 64) | 5678);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], (0x8888 << 64) | 1234);
}

#[test]
fn packed_transfers_are_128_bit_and_handle_source_aliases() {
    let (mut cpu, mut memory) = machine(&[
        (28 << 26) | r(1, 2, 1, 14, 9),  // PCPYLD $1,$1,$2
        (28 << 26) | r(1, 2, 2, 14, 41), // PCPYUD $2,$1,$2
        (28 << 26) | r(1, 2, 3, 18, 9),  // PAND
    ]);
    cpu.r[1] = (11 << 64) | 22;
    cpu.r[2] = (33 << 64) | 44;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], (22 << 64) | 44);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[2], (33 << 64) | 22);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], cpu.r[1] & cpu.r[2]);
}

#[test]
fn zero_is_constant_and_loads_to_zero_still_fault() {
    let (mut cpu, mut memory) = machine(&[i(9, 0, 0, 100), i(9, 0, 1, 1), i(35, 2, 0, 0)]);
    cpu.r[0] = u128::MAX;
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.r[0], cpu.r[1]), (0, 1));
    cpu.r[2] = 1;
    assert!(matches!(cpu.step(&mut memory), Err(CpuError::Memory(_))));
}

#[test]
fn syscall_and_break_in_delay_slot_advance_to_pending_target() {
    for (fun, expected) in [
        (12, StepOutcome::Syscall { code: 123 }),
        (13, StepOutcome::Break { code: 123 }),
    ] {
        let (mut cpu, mut memory) = machine(&[i(4, 0, 0, 3), 123 << 6 | fun]);
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.step(&mut memory), Ok(expected));
        assert_eq!(cpu.pc, START + 16);
        assert!(!cpu.in_delay_slot());
    }
}

#[test]
fn packed_signed_multiply_add_and_subtract_wrap_even_with_zero_or_aliased_destination() {
    let (mut cpu, mut memory) = machine(&[
        (28 << 26) | r(1, 2, 0, 0, 9), // pmaddw zero,r1,r2
        (28 << 26) | r(1, 2, 1, 4, 9), // pmsubw r1,r1,r2
    ]);
    cpu.r[1] = 1 | (u128::from(u32::MAX) << 64);
    cpu.r[2] = 1 | (1 << 64);
    cpu.hi = u64::MAX.into();
    cpu.lo = u64::MAX.into();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[0], 0);
    assert_eq!(cpu.hi, u128::MAX << 64);
    assert_eq!(cpu.lo, u128::MAX << 64);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], u128::from(u64::MAX));
    assert_eq!(cpu.hi, u128::from(u64::MAX));
    assert_eq!(cpu.lo, u128::from(u64::MAX));
}

#[test]
fn unsupported_coprocessor_packed_and_cache_instructions_are_errors() {
    for word in [
        (16 << 26) | (25 << 11) | 2, // Performance counter select 2 does not exist.
        (16 << 26) | (24 << 11),     // The debug registers are not modelled.
        (17 << 26) | (17 << 21),     // No double-precision format on EE.
        18 << 26,
        (28 << 26) | (1 << 6) | 9, // Reserved MMI2 sub-op.
        47 << 26,
        0x7000_0003,
        r(1, 2, 0, 0, 0x1c), // DMULT: not present on R5900.
        r(1, 2, 0, 0, 0x1d), // DMULTU
        r(1, 2, 0, 0, 0x1e), // DDIV
        r(1, 2, 0, 0, 0x1f), // DDIVU
    ] {
        let (mut cpu, mut memory) = machine(&[word]);
        let before = cpu.clone();
        assert_eq!(
            cpu.step(&mut memory),
            Err(CpuError::ReservedInstruction {
                pc: START,
                instruction: word
            })
        );
        assert_eq!(cpu, before);
    }
}

#[test]
fn signed_and_unsigned_loads_have_distinct_extensions_and_scalar_stores_limit_width() {
    let (mut cpu, mut memory) = machine(&[
        i(32, 1, 2, 0),
        i(36, 1, 3, 0),
        i(33, 1, 4, 0),
        i(37, 1, 5, 0),
        i(35, 1, 6, 0),
        i(39, 1, 7, 0),
        i(40, 1, 8, 8),
        i(41, 1, 8, 10),
        i(43, 1, 8, 12),
    ]);
    memory.write_u64(0x100, 0x1122_3344_ffff_ff80).unwrap();
    memory.write_u64(0x108, u64::MAX).unwrap();
    cpu.r[1] = 0x100;
    cpu.r[8] = 0x1234_5678;
    for _ in 0..9 {
        cpu.step(&mut memory).unwrap();
    }
    assert_eq!(cpu.r[2], u128::from(-128i64 as u64));
    assert_eq!(cpu.r[3], 128);
    assert_eq!(cpu.r[4], u128::from(-128i64 as u64));
    assert_eq!(cpu.r[5], 0xff80);
    assert_eq!(cpu.r[6], sx(0xffff_ff80));
    assert_eq!(cpu.r[7], 0xffff_ff80);
    assert_eq!(memory.read_u64(0x108).unwrap(), 0x1234_5678_5678_ff78);
}

#[test]
fn link_addresses_in_kernel_aliases_are_zero_extended_and_preserve_upper_half() {
    // R5900 PC is 32 bits. PCSX2's interpreter _SetLink stores the unsigned
    // PC+8 in low64, including for addresses in kseg0/kseg1.
    for alias in [0, 0x8000_0000, 0xa000_0000] {
        for word in [
            (3 << 26) | ((START + 0x100) >> 2), // JAL
            r(1, 0, 31, 0, 9),                  // JALR
            i(1, 0, 16, 5),                     // BLTZAL: untaken but still links
            i(1, 0, 17, 5),                     // BGEZAL
            i(1, 0, 18, 5),                     // BLTZALL: untaken, annuls
            i(1, 0, 19, 5),                     // BGEZALL
        ] {
            let (mut cpu, mut memory) = machine(&[word, 0]);
            cpu.jump(START | alias);
            cpu.r[1] = u128::from((START + 0x100) | alias);
            cpu.r[31] = 0xfeed_face_dead_beef_u128 << 64;
            cpu.step(&mut memory).unwrap();
            assert_eq!(
                cpu.r[31],
                (0xfeed_face_dead_beef_u128 << 64) | u128::from((START | alias) + 8)
            );
        }
    }
}

#[test]
fn plzcw_counts_redundant_sign_bits_and_keeps_upper_half() {
    for (source, expected) in [
        (0x0000_0000_ffff_ffff, 0x0000_001f_0000_001f),
        (0x8000_0000_7fff_ffff, 0),
        (0xf000_0000_0000_0001, 0x0000_0003_0000_001e),
    ] {
        let (mut cpu, mut memory) = machine(&[(28 << 26) | r(1, 0, 2, 0, 4)]);
        cpu.r[1] = source;
        cpu.r[2] = 0x9876_5432_1000_ffff_u128 << 64;
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.r[2], (0x9876_5432_1000_ffff_u128 << 64) | expected);
    }
}
