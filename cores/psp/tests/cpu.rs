use psp::{Cpu, CpuError, Memory, MemoryError, StepOutcome};

const ENTRY: u32 = 0x0880_0000;
const DATA: u32 = 0x0881_0000;
#[test]
fn allegrex_ll_sc_matches_hardware_stores_loads_and_different_word_vectors() {
    // pspautotests/cpu/lsu/llsc.expected: guest SW, LW and a second LL
    // preserve the bit; SC succeeds even at a different address.
    for between in [
        0,
        immediate(43, 1, 5, 0),
        immediate(43, 1, 5, 4),
        immediate(35, 1, 5, 0),
        immediate(48, 1, 5, 8),
    ] {
        for offset in [0, 4, 12] {
            let (mut cpu, mut memory) =
                program(&[immediate(48, 1, 2, 0), between, immediate(56, 1, 3, offset)]);
            for (index, value) in [0x1111_1111, 0x2222_2222, 0x3333_3333, 0x4444_4444]
                .into_iter()
                .enumerate()
            {
                memory.write_u32(DATA + index as u32 * 4, value).unwrap();
            }
            cpu.r[1] = DATA;
            cpu.r[3] = 0xaaaa_aaaa;
            cpu.r[5] = 0x77;
            for _ in 0..3 {
                cpu.step(&mut memory).unwrap();
            }
            assert_eq!(cpu.r[3], 1, "between={between:08x}, offset={offset}");
            assert_eq!(memory.read_u32(DATA + offset as u32).unwrap(), 0xaaaa_aaaa);
        }
    }
}

#[test]
fn sc_needs_an_ll_but_successful_sc_keeps_the_allegrex_bit_set() {
    let (mut cpu, mut memory) = program(&[
        immediate(56, 1, 3, 0),
        immediate(48, 1, 2, 0),
        immediate(56, 1, 3, 0),
        immediate(56, 1, 4, 4),
        immediate(48, 1, 0, 0),
        immediate(56, 1, 0, 0),
    ]);
    memory.write_u32(DATA, 7).unwrap();
    cpu.r[1] = DATA;
    cpu.r[3] = 0xaaaa_aaaa;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], 0);
    assert_eq!(memory.read_u32(DATA).unwrap(), 7);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[2], 7);
    cpu.r[3] = 0xaaaa_aaaa;
    cpu.r[4] = 0xbbbb_bbbb;
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.r[3], cpu.r[4]), (1, 1));
    assert_eq!(memory.read_u32(DATA).unwrap(), 0xaaaa_aaaa);
    assert_eq!(memory.read_u32(DATA + 4).unwrap(), 0xbbbb_bbbb);
    cpu.step(&mut memory).unwrap(); // LL $zero still reads and arms LL.
    cpu.step(&mut memory).unwrap(); // SC $zero stores zero; success bit is discarded.
    assert_eq!(cpu.r[0], 0);
    assert_eq!(memory.read_u32(DATA).unwrap(), 0);
}

#[test]
fn guest_branches_delay_slots_and_jal_preserve_atomic_state() {
    let target = ((ENTRY + 12) >> 2) & 0x03ff_ffff;
    for words in [
        vec![
            immediate(48, 1, 2, 0),
            immediate(9, 2, 3, 1),
            immediate(4, 0, 0, 1),
            0,
            immediate(56, 1, 3, 0),
        ],
        vec![
            immediate(48, 1, 2, 0),
            (3 << 26) | target,
            0,
            immediate(56, 1, 3, 0),
        ],
    ] {
        let (mut cpu, mut memory) = program(&words);
        memory.write_u32(DATA, 41).unwrap();
        cpu.r[1] = DATA;
        cpu.r[3] = 42;
        for _ in 0..words.len() {
            cpu.step(&mut memory).unwrap();
        }
        assert_eq!(cpu.r[3], 1);
        assert_eq!(memory.read_u32(DATA).unwrap(), 42);
    }
}

#[test]
fn external_writes_including_aliases_and_other_cpu_stores_cancel_the_reservation() {
    for kind in 0..5 {
        let (mut cpu, mut memory) = program(&[immediate(48, 1, 2, 0), immediate(56, 1, 3, 0)]);
        memory.write_u32(DATA, 41).unwrap();
        cpu.r[1] = DATA;
        cpu.r[3] = 42;
        cpu.step(&mut memory).unwrap();
        match kind {
            0 => memory.write_u32(DATA, 0x77).unwrap(),
            1 => memory.write_u32(DATA | 0x4000_0000, 0x77).unwrap(),
            2 => memory.write_u32(DATA + 256, 0x77).unwrap(),
            3 => memory.load(DATA, &0x77u32.to_le_bytes()).unwrap(),
            _ => memory.fill(DATA, 4, 0x77).unwrap(),
        }
        let before = memory.read_u32(DATA).unwrap();
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.r[3], 0);
        assert_eq!(memory.read_u32(DATA).unwrap(), before);
    }
    let (mut first, mut memory) = program(&[immediate(48, 1, 2, 0), immediate(56, 1, 3, 0)]);
    memory
        .write_u32(ENTRY + 0x100, immediate(43, 1, 3, 0))
        .unwrap();
    memory.write_u32(DATA, 41).unwrap();
    let mut second = Cpu::new(ENTRY + 0x100);
    first.r[1] = DATA;
    first.r[3] = 42;
    second.r[1] = DATA;
    second.r[3] = 77;
    first.step(&mut memory).unwrap();
    second.step(&mut memory).unwrap();
    first.step(&mut memory).unwrap();
    assert_eq!(first.r[3], 0);
    assert_eq!(memory.read_u32(DATA).unwrap(), 77);
}

#[test]
fn a_guest_store_cannot_rearm_a_reservation_already_cancelled_by_external_write() {
    let (mut cpu, mut memory) = program(&[
        immediate(48, 1, 2, 0),
        immediate(43, 1, 3, 4),
        immediate(56, 1, 4, 0),
    ]);
    memory.write_u32(DATA, 41).unwrap();
    cpu.r[1] = DATA;
    cpu.r[3] = 77;
    cpu.r[4] = 42;
    cpu.step(&mut memory).unwrap();
    memory.write_u32(DATA + 256, 9).unwrap();
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[4], 0);
    assert_eq!(memory.read_u32(DATA).unwrap(), 41);
}

#[test]
fn exceptions_syscalls_host_jumps_and_explicit_context_clears_cancel_ll() {
    for trap in [0x0000_000c, 0x0000_000d, immediate(8, 5, 6, 1)] {
        let (mut cpu, mut memory) =
            program(&[immediate(48, 1, 2, 0), trap, immediate(56, 1, 3, 0)]);
        memory.write_u32(DATA, 41).unwrap();
        cpu.r[1] = DATA;
        cpu.r[3] = 42;
        cpu.r[5] = i32::MAX as u32;
        cpu.step(&mut memory).unwrap();
        let outcome = cpu.step(&mut memory);
        if trap & 0xfc00_0000 == 0x2000_0000 {
            assert!(matches!(outcome, Err(CpuError::ArithmeticOverflow { .. })));
            // Resume past the fault without a host jump, to isolate fault clearing.
            cpu.pc = ENTRY + 8;
            cpu.next_pc = ENTRY + 12;
        } else {
            assert!(matches!(
                outcome,
                Ok(StepOutcome::Syscall { .. } | StepOutcome::Break { .. })
            ));
        }
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.r[3], 0);
        assert_eq!(memory.read_u32(DATA).unwrap(), 41);
    }
    for host_jump in [false, true] {
        let (mut cpu, mut memory) = program(&[immediate(48, 1, 2, 0), immediate(56, 1, 3, 0)]);
        memory.write_u32(DATA, 41).unwrap();
        cpu.r[1] = DATA;
        cpu.r[3] = 42;
        cpu.step(&mut memory).unwrap();
        if host_jump {
            cpu.jump(ENTRY + 4);
        } else {
            cpu.clear_reservation();
        }
        cpu.step(&mut memory).unwrap();
        assert_eq!(cpu.r[3], 0);
    }
}

#[test]
fn ll_and_sc_validate_addresses_even_for_zero_register_or_failed_sc() {
    for opcode in [48, 56] {
        for address in [DATA + 1, 0x0a00_0000] {
            let (mut cpu, mut memory) = program(&[immediate(opcode, 1, 2, 0)]);
            cpu.r[1] = address;
            cpu.r[2] = 0xaaaa_aaaa;
            assert!(matches!(cpu.step(&mut memory), Err(CpuError::Memory(_))));
            assert_eq!(cpu.pc, ENTRY);
            assert_eq!(cpu.r[2], 0xaaaa_aaaa);
        }
    }
    let (mut cpu, mut memory) = program(&[immediate(48, 1, 0, 0)]);
    cpu.r[1] = 0x0a00_0000;
    assert!(matches!(cpu.step(&mut memory), Err(CpuError::Memory(_))));
}

#[test]
fn empty_or_failed_host_writes_do_not_invalidate_a_valid_atomic_sequence() {
    let (mut cpu, mut memory) = program(&[immediate(48, 1, 2, 0), immediate(56, 1, 3, 0)]);
    memory.write_u32(DATA, 41).unwrap();
    cpu.r[1] = DATA;
    cpu.r[3] = 42;
    cpu.step(&mut memory).unwrap();
    memory.load(DATA, &[]).unwrap();
    memory.fill(DATA, 0, 0).unwrap();
    assert!(memory.write_u32(0x0a00_0000, 7).is_err());
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[3], 1);
    assert_eq!(memory.read_u32(DATA).unwrap(), 42);
}

fn immediate(op: u32, rs: u32, rt: u32, value: i16) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | u32::from(value as u16)
}

fn register(rs: u32, rt: u32, rd: u32, shift: u32, function: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | (shift << 6) | function
}

fn program(words: &[u32]) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    for (index, word) in words.iter().enumerate() {
        memory.write_u32(ENTRY + index as u32 * 4, *word).unwrap();
    }
    (Cpu::new(ENTRY), memory)
}

fn execute(cpu: &mut Cpu, memory: &mut Memory, word: u32) {
    cpu.jump(ENTRY);
    memory.write_u32(ENTRY, word).unwrap();
    assert_eq!(cpu.step(memory), Ok(StepOutcome::Executed));
}

#[test]
fn immediate_arithmetic_sign_extension_and_unsigned_comparison() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = 0x8000_0000;
    for (op, value, expected) in [
        (9, -1, 0x7fff_ffff), // ADDIU wraps and sign extends.
        (10, -1, 1),          // SLTI compares signed.
        (11, -1, 1),          // SLTIU sign extends before unsigned comparison.
        (12, -1, 0),          // ANDI zero extends.
        (13, -1, 0x8000_ffff),
        (14, -1, 0x8000_ffff),
        (15, -1, 0xffff_0000),
    ] {
        execute(&mut cpu, &mut memory, immediate(op, 1, 2, value));
        assert_eq!(cpu.r[2], expected, "opcode {op}");
    }
}

#[test]
fn signed_overflow_keeps_pc_and_destination_for_debugging() {
    let (mut cpu, mut memory) = program(&[immediate(8, 1, 2, 1)]);
    cpu.r[1] = i32::MAX as u32;
    cpu.r[2] = 0x1234;
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::ArithmeticOverflow { pc: ENTRY })
    );
    assert_eq!((cpu.pc, cpu.next_pc, cpu.r[2]), (ENTRY, ENTRY + 4, 0x1234));
    memory.write_u32(ENTRY, register(1, 3, 2, 0, 0x22)).unwrap();
    cpu.r[1] = i32::MIN as u32;
    cpu.r[3] = 1;
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::ArithmeticOverflow { pc: ENTRY })
    );
    assert_eq!(cpu.r[2], 0x1234);
}

#[test]
fn zero_register_remains_zero_and_faulting_loads_are_not_skipped() {
    let (mut cpu, mut memory) = program(&[immediate(9, 0, 0, 42), immediate(35, 0, 0, 0)]);
    cpu.r[0] = u32::MAX; // A debugger cannot override $zero.
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[0], 0);
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory(MemoryError::Unmapped { .. }))
    ));
    assert_eq!(cpu.pc, ENTRY + 4);
}

#[test]
fn logical_arithmetic_and_conditional_moves() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = 0xffff_fff0;
    cpu.r[2] = 0x0000_000f;
    for (function, expected) in [
        (0x21, 0xffff_ffff),
        (0x23, 0xffff_ffe1),
        (0x24, 0),
        (0x25, 0xffff_ffff),
        (0x26, 0xffff_ffff),
        (0x27, 0),
        (0x2a, 1),
        (0x2b, 0),
        (0x2c, 15),
        (0x2d, 0xffff_fff0),
    ] {
        execute(&mut cpu, &mut memory, register(1, 2, 3, 0, function));
        assert_eq!(cpu.r[3], expected, "function {function}");
    }
    cpu.r[3] = 42;
    execute(&mut cpu, &mut memory, register(1, 2, 3, 0, 0x0a));
    assert_eq!(cpu.r[3], 42);
    execute(&mut cpu, &mut memory, register(1, 2, 3, 0, 0x0b));
    assert_eq!(cpu.r[3], cpu.r[1]);
}

#[test]
fn shifts_rotates_and_allegrex_bit_operations() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = 36;
    cpu.r[2] = 0x8123_4567;
    for (word, expected) in [
        (register(0, 2, 3, 4, 0x00), 0x1234_5670),
        (register(0, 2, 3, 4, 0x02), 0x0812_3456),
        (register(1, 2, 3, 4, 0x02), 0x7812_3456),
        (register(0, 2, 3, 4, 0x03), 0xf812_3456),
        (register(1, 2, 3, 0, 0x04), 0x1234_5670),
        (register(1, 2, 3, 1, 0x06), 0x7812_3456),
        (register(1, 2, 3, 0, 0x07), 0xf812_3456),
        ((31 << 26) | register(0, 2, 3, 2, 0x20), 0x2381_6745),
        ((31 << 26) | register(0, 2, 3, 3, 0x20), 0x6745_2381),
        ((31 << 26) | register(0, 2, 3, 16, 0x20), 0x67),
        ((31 << 26) | register(0, 2, 3, 24, 0x20), 0x4567),
        ((31 << 26) | register(0, 2, 3, 20, 0x20), 0xe6a2_c481),
    ] {
        execute(&mut cpu, &mut memory, word);
        assert_eq!(cpu.r[3], expected, "instruction {word:#010x}");
    }
    cpu.r[1] = 0xff00_0000;
    execute(&mut cpu, &mut memory, register(1, 0, 3, 0, 0x16));
    assert_eq!(cpu.r[3], 0);
    execute(&mut cpu, &mut memory, register(1, 0, 3, 0, 0x17));
    assert_eq!(cpu.r[3], 8);
}

#[test]
fn ext_ins_cover_full_word_and_preserve_other_bits() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = 0x1234_5678;
    cpu.r[2] = 0xffff_ffff;
    execute(&mut cpu, &mut memory, (31 << 26) | register(1, 2, 7, 4, 0));
    assert_eq!(cpu.r[2], 0x67);
    cpu.r[2] = 0xffff_ffff;
    execute(&mut cpu, &mut memory, (31 << 26) | register(1, 2, 11, 4, 4));
    assert_eq!(cpu.r[2], 0xffff_f78f);
    execute(&mut cpu, &mut memory, (31 << 26) | register(1, 2, 31, 0, 0));
    assert_eq!(cpu.r[2], cpu.r[1]);
    execute(&mut cpu, &mut memory, (31 << 26) | register(1, 2, 31, 0, 4));
    assert_eq!(cpu.r[2], cpu.r[1]);
}

#[test]
fn taken_branch_executes_its_delay_slot_once() {
    let (mut cpu, mut memory) = program(&[
        immediate(4, 0, 0, 2),
        immediate(9, 0, 1, 10),
        immediate(9, 0, 1, 20),
        immediate(9, 1, 1, 1),
    ]);
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.in_delay_slot()),
        (ENTRY + 4, ENTRY + 12, true)
    );
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        (cpu.pc, cpu.r[1], cpu.in_delay_slot()),
        (ENTRY + 12, 10, false)
    );
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], 11);
}

#[test]
fn untaken_branch_likely_annuls_delay_slot() {
    let (mut cpu, mut memory) =
        program(&[immediate(21, 0, 0, 2), 0xffff_ffff, immediate(9, 0, 1, 99)]);
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.in_delay_slot()),
        (ENTRY + 8, ENTRY + 12, false)
    );
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], 99);
}

#[test]
fn untaken_ordinary_branch_still_executes_delay_slot() {
    let (mut cpu, mut memory) = program(&[immediate(5, 0, 0, 2), immediate(9, 0, 1, 7)]);
    cpu.step(&mut memory).unwrap();
    assert!(cpu.in_delay_slot());
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.pc, cpu.r[1]), (ENTRY + 8, 7));
}

#[test]
fn backwards_branch_sign_extends_offset() {
    let (mut cpu, mut memory) = program(&[immediate(4, 0, 0, -1), immediate(9, 1, 1, 1)]);
    for _ in 0..4 {
        cpu.step(&mut memory).unwrap();
    }
    assert_eq!((cpu.pc, cpu.r[1]), (ENTRY, 2));
}

#[test]
fn linking_branches_read_old_ra_and_link_when_untaken() {
    let (mut cpu, mut memory) = program(&[immediate(1, 31, 16, 3), 0]);
    cpu.r[31] = u32::MAX; // BLTZAL must compare this before linking.
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.r[31], cpu.next_pc), (ENTRY + 8, ENTRY + 16));
    cpu.jump(ENTRY);
    cpu.r[31] = 1;
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.r[31], cpu.next_pc), (ENTRY + 8, ENTRY + 8));
}

#[test]
fn jal_and_jalr_capture_link_and_old_target() {
    let target = ENTRY + 16;
    let (mut cpu, mut memory) = program(&[(3 << 26) | (target >> 2), 0]);
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.r[31], cpu.next_pc), (ENTRY + 8, target));
    cpu.r[1] = target | 3;
    execute_jump(&mut cpu, &mut memory, register(1, 0, 1, 0, 9));
    assert_eq!((cpu.r[1], cpu.next_pc), (ENTRY + 8, target));
}

fn execute_jump(cpu: &mut Cpu, memory: &mut Memory, word: u32) {
    cpu.jump(ENTRY);
    memory.write_u32(ENTRY, word).unwrap();
    cpu.step(memory).unwrap();
}

#[test]
fn syscall_in_delay_slot_resumes_at_branch_target() {
    let (mut cpu, mut memory) = program(&[immediate(4, 0, 0, 2), (12345 << 6) | 12]);
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        cpu.step(&mut memory),
        Ok(StepOutcome::Syscall { code: 12345 })
    );
    assert_eq!((cpu.pc, cpu.in_delay_slot()), (ENTRY + 12, false));
    memory.write_u32(ENTRY + 12, (65535 << 6) | 13).unwrap();
    assert_eq!(
        cpu.step(&mut memory),
        Ok(StepOutcome::Break { code: 65535 })
    );
    assert_eq!(cpu.pc, ENTRY + 16);
}

#[test]
fn nested_control_transfers_fault_before_writing_a_link_register() {
    let (mut cpu, mut memory) = program(&[immediate(4, 0, 0, 2), 0]);
    cpu.r[5] = 123;
    cpu.r[31] = 456;
    cpu.step(&mut memory).unwrap();
    // Check every decoder arm, including the reserved VFPU condition selectors
    // for which the delay-slot exception takes priority over an illegal opcode.
    let mut branches = vec![register(1, 0, 0, 0, 8), register(1, 0, 5, 0, 9)];
    for opcode in (2..=7).chain(20..=23) {
        branches.push(immediate(opcode, 1, 0, 1));
    }
    for rt in (0..=3).chain(16..=19) {
        branches.push(immediate(1, 1, rt, 1));
    }
    for rt in 0..4 {
        branches.push(immediate(17, 8, rt, 1));
    }
    for rt in 0..32 {
        branches.push(immediate(18, 8, rt, 1));
    }
    for word in branches {
        memory.write_u32(ENTRY + 4, word).unwrap();
        assert_eq!(
            cpu.step(&mut memory),
            Err(CpuError::BranchInDelaySlot { pc: ENTRY + 4 }),
            "instruction {word:08x}",
        );
        assert_eq!((cpu.r[5], cpu.r[31]), (123, 456));
        assert_eq!((cpu.pc, cpu.next_pc), (ENTRY + 4, ENTRY + 12));
        assert!(cpu.in_delay_slot());
    }
}

#[test]
fn nested_branches_and_unsupported_instructions_stop_explicitly() {
    let (mut cpu, mut memory) = program(&[immediate(4, 0, 0, 2), immediate(4, 0, 0, 0)]);
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::BranchInDelaySlot { pc: ENTRY + 4 })
    );
    assert_eq!((cpu.pc, cpu.next_pc), (ENTRY + 4, ENTRY + 12));
    cpu.jump(ENTRY);
    memory.write_u32(ENTRY, 0x4620_0000).unwrap(); // ADD.D: Allegrex has no double precision.
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::ReservedInstruction {
            pc: ENTRY,
            instruction: 0x4620_0000
        })
    );
    assert_eq!(cpu.pc, ENTRY);
}

#[test]
fn multiply_accumulate_and_divide_edge_cases() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = (-7_i32) as u32;
    cpu.r[2] = 3;
    execute(&mut cpu, &mut memory, register(1, 2, 0, 0, 0x18));
    assert_eq!((cpu.hi, cpu.lo), (u32::MAX, (-21_i32) as u32));
    execute(&mut cpu, &mut memory, register(1, 2, 0, 0, 0x1c));
    assert_eq!((cpu.hi, cpu.lo), (u32::MAX, (-42_i32) as u32));
    execute(&mut cpu, &mut memory, register(1, 2, 0, 0, 0x2e));
    assert_eq!((cpu.hi, cpu.lo), (u32::MAX, (-21_i32) as u32));
    execute(&mut cpu, &mut memory, register(1, 2, 0, 0, 0x1a));
    assert_eq!((cpu.hi, cpu.lo), (u32::MAX, (-2_i32) as u32));
    for (a, b, function, hi, lo) in [
        (0x8000_0000, u32::MAX, 0x1a, 0, 0x8000_0000),
        (0xffff_ffff, 0, 0x1a, 0xffff_ffff, 1),
        (7, 0, 0x1a, 7, u32::MAX),
        (7, 0, 0x1b, 7, 0xffff),
        (0x10000, 0, 0x1b, 0x10000, u32::MAX),
    ] {
        cpu.r[1] = a;
        cpu.r[2] = b;
        execute(&mut cpu, &mut memory, register(1, 2, 0, 0, function));
        assert_eq!((cpu.hi, cpu.lo), (hi, lo));
    }
}

#[test]
fn loads_are_little_endian_sign_extended_and_have_no_load_delay() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = DATA;
    memory.write_u32(DATA, 0x8765_4381).unwrap();
    for (op, offset, expected) in [
        (32, 0, 0xffff_ff81),
        (36, 0, 0x81),
        (33, 2, 0xffff_8765),
        (37, 2, 0x8765),
        (35, 0, 0x8765_4381),
    ] {
        execute(&mut cpu, &mut memory, immediate(op, 1, 2, offset));
        assert_eq!(cpu.r[2], expected);
        execute(&mut cpu, &mut memory, register(2, 0, 3, 0, 0x21));
        assert_eq!(cpu.r[3], expected);
    }
    cpu.jump(ENTRY);
    memory.write_u32(ENTRY, immediate(35, 1, 2, 1)).unwrap();
    assert_eq!(
        cpu.step(&mut memory),
        Err(CpuError::Memory(MemoryError::Unaligned {
            address: DATA + 1,
            alignment: 4
        }))
    );
    assert_eq!(cpu.pc, ENTRY);
}

#[test]
fn unaligned_word_load_pairs_work_at_every_byte_offset() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = DATA;
    memory
        .load(DATA, &[0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87])
        .unwrap();
    for offset in 0..4_i16 {
        cpu.r[2] = 0xdead_beef;
        execute(&mut cpu, &mut memory, immediate(34, 1, 2, offset + 3));
        execute(&mut cpu, &mut memory, immediate(38, 1, 2, offset));
        let expected = u32::from_le_bytes(
            memory
                .read(DATA + offset as u32, 4)
                .unwrap()
                .try_into()
                .unwrap(),
        );
        assert_eq!(cpu.r[2], expected, "offset {offset}");
    }
}

#[test]
fn unaligned_word_store_pairs_preserve_neighboring_bytes() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = DATA;
    cpu.r[2] = 0x7856_3412;
    for offset in 0..4_i16 {
        memory.fill(DATA, 8, 0xaa).unwrap();
        execute(&mut cpu, &mut memory, immediate(42, 1, 2, offset + 3));
        execute(&mut cpu, &mut memory, immediate(46, 1, 2, offset));
        let mut expected = [0xaa; 8];
        expected[offset as usize..offset as usize + 4].copy_from_slice(&cpu.r[2].to_le_bytes());
        assert_eq!(memory.read(DATA, 8).unwrap(), expected);
    }
}

fn vector_memory(opcode: u32, base: u32, encoded: u8, offset: i16, right: bool) -> u32 {
    (opcode << 26)
        | (base << 21)
        | (u32::from(encoded & 31) << 16)
        | u32::from(offset as u16 & 0xfffc)
        | u32::from((encoded >> 5) & if matches!(opcode, 50 | 58) { 3 } else { 1 })
        | if right { 2 } else { 0 }
}

#[test]
fn vfpu_cpu_transfers_and_arithmetic_share_the_scalar_aliases() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = 2_f32.to_bits();
    execute(
        &mut cpu,
        &mut memory,
        (18 << 26) | (7 << 21) | (1 << 16) | 4,
    ); // MTV S100
    assert_eq!(cpu.vfpu.read_scalar(4).unwrap(), 2_f32.to_bits());
    execute(
        &mut cpu,
        &mut memory,
        (18 << 26) | (3 << 21) | (2 << 16) | 4,
    ); // MFV
    assert_eq!(cpu.r[2], 2_f32.to_bits());
    cpu.vfpu
        .write_vector(0, 4, [1., 2., 3., 4.].map(f32::to_bits))
        .unwrap();
    cpu.vfpu
        .write_vector(4, 4, [5., 6., 7., 8.].map(f32::to_bits))
        .unwrap();
    execute(&mut cpu, &mut memory, 0x6000_8080 | (4 << 16) | 8); // VADD.Q C200,C000,C100
    assert_eq!(
        cpu.vfpu.read_vector(8, 4).unwrap(),
        [6., 8., 10., 12.].map(f32::to_bits)
    );
    cpu.r[1] = u32::MAX;
    execute(
        &mut cpu,
        &mut memory,
        (18 << 26) | (7 << 21) | (1 << 16) | 130,
    ); // MTVC D
    execute(
        &mut cpu,
        &mut memory,
        (18 << 26) | (3 << 21) | (2 << 16) | 130,
    ); // MFVC D
    assert_eq!(cpu.r[2], 0x0fff);
    let cloned = cpu.clone();
    assert_eq!(cloned.vfpu, cpu.vfpu);
}

#[test]
fn vfpu_memory_transfers_preserve_raw_bits_and_pending_prefixes() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.r[1] = DATA;
    let values = [0x7f80_0001, 0x8000_0000, 1, 0x1234_5678];
    for (index, value) in values.into_iter().enumerate() {
        memory.write_u32(DATA + index as u32 * 4, value).unwrap();
    }
    cpu.vfpu.control[2] = 0x0f00;
    execute(&mut cpu, &mut memory, vector_memory(54, 1, 4, 0, false));
    assert_eq!(cpu.vfpu.read_vector(4, 4).unwrap(), values);
    assert_eq!(cpu.vfpu.control[2], 0x0f00);
    execute(&mut cpu, &mut memory, vector_memory(62, 1, 4, 16, false));
    assert_eq!(
        memory.read(DATA, 16).unwrap(),
        memory.read(DATA + 16, 16).unwrap()
    );
    execute(&mut cpu, &mut memory, vector_memory(50, 1, 97, 0, false));
    assert_eq!(cpu.vfpu.read_scalar(97).unwrap(), values[0]);
    execute(&mut cpu, &mut memory, vector_memory(58, 1, 97, 32, false));
    assert_eq!(memory.read_u32(DATA + 32).unwrap(), values[0]);
    cpu.r[1] = DATA + 4;
    cpu.jump(ENTRY);
    memory
        .write_u32(ENTRY, vector_memory(54, 1, 4, 0, false))
        .unwrap();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory(MemoryError::Unaligned {
            alignment: 16,
            ..
        }))
    ));
    assert_eq!(cpu.vfpu.read_vector(4, 4).unwrap(), values);
    assert_eq!(cpu.pc, ENTRY);
}

#[test]
fn vfpu_partial_quadword_pairs_cover_all_four_word_offsets() {
    let (mut cpu, mut memory) = program(&[]);
    for index in 0..8 {
        memory.write_u32(DATA + index * 4, index + 10).unwrap();
    }
    for offset in 0..4 {
        cpu.r[1] = DATA + offset * 4;
        execute(&mut cpu, &mut memory, vector_memory(53, 1, 0, 12, false)); // LVL.Q
        execute(&mut cpu, &mut memory, vector_memory(53, 1, 0, 0, true)); // LVR.Q
        assert_eq!(
            cpu.vfpu.read_vector(0, 4).unwrap(),
            [10 + offset, 11 + offset, 12 + offset, 13 + offset]
        );
    }
    let values = [0x1234_5678, 0x9abc_def0, 0x1122_3344, 0x5566_7788];
    cpu.vfpu.write_vector(0, 4, values).unwrap();
    for offset in 0..4 {
        memory.fill(DATA, 32, 0xaa).unwrap();
        cpu.r[1] = DATA + offset * 4;
        execute(&mut cpu, &mut memory, vector_memory(61, 1, 0, 12, false)); // SVL.Q
        execute(&mut cpu, &mut memory, vector_memory(61, 1, 0, 0, true)); // SVR.Q
        let mut expected = [0xaa; 32];
        for (index, value) in values.into_iter().enumerate() {
            let start = offset as usize * 4 + index * 4;
            expected[start..start + 4].copy_from_slice(&value.to_le_bytes());
        }
        assert_eq!(memory.read(DATA, 32).unwrap(), expected);
    }
}

#[test]
fn vfpu_branches_use_selected_condition_and_likely_slots() {
    let (mut cpu, mut memory) = program(&[]);
    cpu.vfpu.control[3] = 1 << 4; // Any-lane condition.
    memory
        .write_u32(ENTRY, (18 << 26) | (8 << 21) | (17 << 16) | 2)
        .unwrap(); // BVT any
    memory.write_u32(ENTRY + 4, immediate(9, 0, 1, 7)).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.pc, cpu.next_pc), (ENTRY + 4, ENTRY + 12));
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.pc, cpu.r[1]), (ENTRY + 12, 7));
    cpu.jump(ENTRY);
    memory
        .write_u32(ENTRY, (18 << 26) | (8 << 21) | (19 << 16) | 2)
        .unwrap(); // BVTL any
    cpu.vfpu.control[3] = 0;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.pc, ENTRY + 8);
}
