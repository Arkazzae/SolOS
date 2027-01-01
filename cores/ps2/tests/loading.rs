use ps2::elf::{self, LoadError};
use ps2::memory::{Memory, RAM_SIZE, SCRATCHPAD_BASE};
use ps2::{CpuError, Ps2, StopReason};

const ENTRY: u32 = 0x1000;
const PAYLOAD: usize = 0x100;

fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn word(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn program_header(bytes: &mut [u8], index: usize, fields: [u32; 8]) {
    for (field, value) in fields.into_iter().enumerate() {
        word(bytes, 52 + index * 32 + field * 4, value);
    }
}

fn executable() -> Vec<u8> {
    let mut bytes = vec![0; 0x140];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 2); // ET_EXEC
    half(&mut bytes, 18, 8); // EM_MIPS
    word(&mut bytes, 20, 1);
    word(&mut bytes, 24, ENTRY);
    word(&mut bytes, 28, 52);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 1);
    program_header(
        &mut bytes,
        0,
        [1, PAYLOAD as u32, ENTRY, ENTRY, 8, 16, 5, 16],
    );
    bytes[PAYLOAD..PAYLOAD + 8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
    bytes
}

fn add_data_segment(bytes: &mut [u8], address: u32) {
    half(bytes, 44, 2);
    program_header(bytes, 1, [1, 0x120, address, address, 4, 8, 6, 0]);
    bytes[0x120..0x124].copy_from_slice(&[0xaa, 0xbb, 0xcc, 0xdd]);
}

fn add_sections(bytes: &mut Vec<u8>) {
    bytes.resize(0x140 + 80, 0);
    word(bytes, 32, 0x140);
    half(bytes, 46, 40);
    half(bytes, 48, 2);
    word(bytes, 0x140 + 40 + 4, 1); // SHT_PROGBITS
    word(bytes, 0x140 + 40 + 16, 0x130);
    word(bytes, 0x140 + 40 + 20, 4);
}

#[test]
fn loads_segments_and_zeroes_only_bss_through_shared_ram_aliases() {
    let mut bytes = executable();
    add_data_segment(&mut bytes, 0xa000_2000);
    let mut memory = Memory::new();
    memory.fill(ENTRY - 4, 24, 0xef).unwrap();
    memory.fill(0x2000, 12, 0xef).unwrap();
    let image = elf::load(&bytes, &mut memory).unwrap();
    assert_eq!(image.entry, ENTRY);
    assert_eq!(image.segments.len(), 2);
    assert_eq!(image.segments[0].file_size, 8);
    assert_eq!(image.segments[0].memory_size, 16);
    assert_eq!(
        memory.read(0x8000_1000, 8).unwrap(),
        &[1, 2, 3, 4, 5, 6, 7, 8]
    );
    assert_eq!(memory.read(ENTRY + 8, 8).unwrap(), &[0; 8]);
    assert_eq!(memory.read(ENTRY - 4, 4).unwrap(), &[0xef; 4]);
    assert_eq!(memory.read(ENTRY + 16, 4).unwrap(), &[0xef; 4]);
    assert_eq!(
        memory.read(0x2000, 8).unwrap(),
        &[0xaa, 0xbb, 0xcc, 0xdd, 0, 0, 0, 0]
    );
    assert_eq!(memory.read(0x2008, 4).unwrap(), &[0xef; 4]);
}

#[test]
fn file_overlays_use_offset_order_even_when_headers_are_reversed_and_addresses_alias() {
    let mut memory = Memory::new();
    // FFXII-style layout: a shorter, later file segment replaces the beginning
    // of a longer segment at the same physical address. Header order differs
    // from file-offset order so a plain PH-order memcpy would give the wrong result.
    for address in [ENTRY, 0x2000_1000, 0x3000_1000, 0x8000_1000, 0xa000_1000] {
        let mut bytes = executable();
        add_data_segment(&mut bytes, address);
        word(&mut bytes, 84 + 24, 5); // Overlay supplies executable entry bytes.
        let first: [u8; 32] = bytes[52..84].try_into().unwrap();
        let second: [u8; 32] = bytes[84..116].try_into().unwrap();
        bytes[52..84].copy_from_slice(&second);
        bytes[84..116].copy_from_slice(&first);
        memory.fill(ENTRY, 20, 0xef).unwrap();
        let image = elf::load(&bytes, &mut memory).unwrap();
        assert_eq!(image.segments[0].address, address); // Metadata stays in PH order.
        assert_eq!(image.segments[0].file_size, 4);
        assert_eq!(image.segments[1].file_size, 8);
        assert_eq!(
            memory.read(ENTRY, 8).unwrap(),
            &[0xaa, 0xbb, 0xcc, 0xdd, 5, 6, 7, 8]
        );
        assert_eq!(memory.read(ENTRY + 8, 8).unwrap(), &[0; 8]);
        assert_eq!(memory.read(ENTRY + 16, 4).unwrap(), &[0xef; 4]);
    }
}

#[test]
fn equal_file_offsets_preserve_header_order_for_partial_overlays() {
    let mut memory = Memory::new();
    for reversed in [false, true] {
        let mut bytes = executable();
        half(&mut bytes, 44, 2);
        let code = [1, PAYLOAD as u32, ENTRY, ENTRY, 8, 8, 5, 0];
        let overlay = [1, PAYLOAD as u32, 0x8000_1002, 0, 4, 4, 5, 0];
        program_header(&mut bytes, 0, if reversed { overlay } else { code });
        program_header(&mut bytes, 1, if reversed { code } else { overlay });
        elf::load(&bytes, &mut memory).unwrap();
        let expected = if reversed {
            [1, 2, 3, 4, 5, 6, 7, 8]
        } else {
            [1, 2, 1, 2, 3, 4, 7, 8]
        };
        assert_eq!(memory.read(ENTRY, 8).unwrap(), &expected);
    }
}

#[test]
fn later_bss_only_segment_cannot_erase_earlier_file_backed_code() {
    // Tekken 5-style addresses and overlapping BSS shape, with an entirely
    // synthetic eight-byte payload. The BSS-only header has no file extent.
    const CODE: u32 = 14_085_376;
    const BSS: u32 = 4_882_944;
    const BSS_SIZE: u32 = 24_381_296;
    let mut bytes = executable();
    word(&mut bytes, 24, CODE);
    program_header(&mut bytes, 0, [1, PAYLOAD as u32, CODE, CODE, 8, 8, 5, 16]);
    half(&mut bytes, 44, 2);
    program_header(&mut bytes, 1, [1, u32::MAX, BSS, BSS, 0, BSS_SIZE, 6, 0]);
    let mut memory = Memory::new();
    memory.fill(BSS - 4, BSS_SIZE as usize + 8, 0xef).unwrap();
    let image = elf::load(&bytes, &mut memory).unwrap();
    assert_eq!(image.segments[1].file_size, 0);
    assert_eq!(memory.read(CODE, 8).unwrap(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(memory.read(CODE - 4, 4).unwrap(), &[0; 4]);
    assert_eq!(memory.read(CODE + 8, 4).unwrap(), &[0; 4]);
    assert_eq!(memory.read(BSS, 4).unwrap(), &[0; 4]);
    assert_eq!(memory.read(BSS + BSS_SIZE - 4, 4).unwrap(), &[0; 4]);
    assert_eq!(memory.read(BSS - 4, 4).unwrap(), &[0xef; 4]);
    assert_eq!(memory.read(BSS + BSS_SIZE, 4).unwrap(), &[0xef; 4]);
}

#[test]
fn noncongruent_file_offset_and_virtual_address_still_copy_to_virtual_address() {
    let mut bytes = executable();
    let address = ENTRY + 0x80;
    word(&mut bytes, 24, address);
    word(&mut bytes, 52 + 8, address);
    word(&mut bytes, 52 + 28, 0x1000);
    let mut memory = Memory::new();
    let image = elf::load(&bytes, &mut memory).unwrap();
    assert_eq!(image.entry, address);
    assert_eq!(image.segments[0].address, address);
    assert_eq!(memory.read(address, 8).unwrap(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(memory.read(ENTRY, 8).unwrap(), &[0; 8]);
}

#[test]
fn every_entry_byte_must_have_an_executable_final_file_writer() {
    let mut memory = Memory::new();
    for byte in 0..4 {
        let mut bytes = executable();
        add_data_segment(&mut bytes, 0xa000_1000 + byte);
        word(&mut bytes, 84 + 16, 1);
        word(&mut bytes, 84 + 20, 1);
        memory.fill(ENTRY, 16, 0x5a).unwrap();
        assert!(matches!(
            elf::load(&bytes, &mut memory),
            Err(LoadError::Invalid(_))
        ));
        assert_eq!(memory.read(ENTRY, 16).unwrap(), &[0x5a; 16]);
        word(&mut bytes, 84 + 24, 5);
        elf::load(&bytes, &mut memory).unwrap();
        let mut expected = [1, 2, 3, 4, 5, 6, 7, 8];
        expected[byte as usize] = 0xaa;
        assert_eq!(memory.read(ENTRY, 8).unwrap(), &expected);
    }
    // A later executable file can restore entry bytes previously supplied by
    // a non-executable segment; only final provenance controls acceptance.
    let mut bytes = executable();
    add_data_segment(&mut bytes, ENTRY);
    word(&mut bytes, 52 + 24, 6);
    word(&mut bytes, 84 + 24, 5);
    elf::load(&bytes, &mut memory).unwrap();
    assert_eq!(memory.read(ENTRY, 4).unwrap(), &[0xaa, 0xbb, 0xcc, 0xdd]);
}

#[test]
fn validates_all_program_headers_and_reginfo_before_changing_any_ram() {
    let mut memory = Memory::new();
    memory.fill(0, RAM_SIZE, 0x5a).unwrap();
    memory.fill(SCRATCHPAD_BASE, 16, 0xa5).unwrap();
    for invalid in 0..7 {
        let mut bytes = executable();
        add_data_segment(&mut bytes, 0x2000);
        match invalid {
            0 => word(&mut bytes, 84 + 4, u32::MAX), // late truncated payload
            1 => word(&mut bytes, 84 + 20, 3),       // file size > memory size
            2 => word(&mut bytes, 84 + 8, 0x1000_0000), // late MMIO destination
            3 => program_header(&mut bytes, 1, [0x7000_0000, 0x13c, 0, 0, 24, 24, 0, 4]),
            // Runtime dynamic-linker/interpreter/TLS requirements are rejected
            // even though section-table metadata is intentionally ignored.
            _ => program_header(&mut bytes, 1, [[2, 3, 7][invalid - 4], 0, 0, 0, 0, 0, 0, 0]),
        }
        assert!(elf::load(&bytes, &mut memory).is_err(), "case {invalid}");
        assert!(
            memory
                .read(0, RAM_SIZE)
                .unwrap()
                .iter()
                .all(|byte| *byte == 0x5a),
            "case {invalid} mutated RAM"
        );
        assert_eq!(memory.read(SCRATCHPAD_BASE, 16).unwrap(), &[0xa5; 16]);
    }
}

#[test]
fn entry_requires_four_file_backed_executable_bytes_and_may_use_an_alias() {
    let mut memory = Memory::new();
    for (entry, file_size, flags) in [
        (ENTRY + 8, 8, 5),
        (ENTRY + 4, 6, 5),
        (ENTRY, 8, 6),
        (ENTRY + 1, 8, 5),
        (0x0200_0000, 8, 5),
    ] {
        let mut bytes = executable();
        word(&mut bytes, 24, entry);
        word(&mut bytes, 52 + 16, file_size);
        word(&mut bytes, 52 + 24, flags);
        assert!(
            elf::load(&bytes, &mut memory).is_err(),
            "{entry:#x}, {file_size}, {flags}"
        );
    }
    let mut bytes = executable();
    word(&mut bytes, 24, 0x8000_1004);
    assert_eq!(elf::load(&bytes, &mut memory).unwrap().entry, 0x8000_1004);
}

#[test]
fn rejects_bad_and_truncated_headers_and_segment_ranges_without_panicking() {
    let mut memory = Memory::new();
    let original = executable();
    for length in (0..84).chain(PAYLOAD..PAYLOAD + 8) {
        assert!(
            elf::load(&original[..length], &mut memory).is_err(),
            "length {length}"
        );
    }
    for (at, value, width) in [
        (0, 0, 1),
        (4, 2, 1),
        (5, 2, 1),
        (6, 0, 1),
        (16, 3, 2),
        (18, 3, 2),
        (20, 0, 4),
        (40, 51, 2),
        (28, 51, 4),
        (28, u32::MAX, 4),
        (42, 31, 2),
        (44, 0, 2),
        (52 + 4, u32::MAX, 4),
        (52 + 16, 17, 4),
        (52 + 8, 0x01ff_fffc, 4),
        (52 + 8, SCRATCHPAD_BASE, 4),
        (52 + 20, u32::MAX, 4),
        (52 + 28, 3, 4),
    ] {
        let mut bytes = original.clone();
        match width {
            1 => bytes[at] = value as u8,
            2 => half(&mut bytes, at, value as u16),
            _ => word(&mut bytes, at, value),
        }
        assert!(
            elf::load(&bytes, &mut memory).is_err(),
            "offset {at}, value {value:#x}"
        );
    }
    assert_eq!(memory.read(ENTRY, 16).unwrap(), &[0; 16]);
}

#[test]
fn ignores_debug_relocations_and_absent_extended_stale_or_truncated_section_tables() {
    let mut memory = Memory::new();
    let mut original = executable();
    add_sections(&mut original);
    assert!(elf::load(&original, &mut memory).is_ok());
    let section = 0x140 + 40;
    for (at, value, width) in [
        (32, u32::MAX, 4),
        (46, 39, 2),
        (48, 0, 2),
        (48, 3, 2),
        (50, 2, 2),
        (50, 0xffff, 2),
        (section + 4, 4, 4),
        (section + 4, 9, 4),
        (section + 4, 6, 4),
        (section + 8, 0x400, 4),
        (section + 16, u32::MAX, 4),
        (section + 20, u32::MAX, 4),
    ] {
        let mut bytes = original.clone();
        if width == 2 {
            half(&mut bytes, at, value as u16);
        } else {
            word(&mut bytes, at, value);
        }
        memory.fill(ENTRY, 16, 0x7b).unwrap();
        assert!(
            elf::load(&bytes, &mut memory).is_ok(),
            "ignored section offset {at}, value {value:#x}"
        );
        assert_eq!(memory.read(ENTRY, 8).unwrap(), &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(memory.read(ENTRY + 8, 8).unwrap(), &[0; 8]);
    }
    // The incomplete metadata lies beyond all consumed program-header data.
    assert!(elf::load(&original[..original.len() - 1], &mut memory).is_ok());
    // A stripped ELF may leave stale offsets and extended string-table indexes.
    let mut stripped = executable();
    word(&mut stripped, 32, u32::MAX);
    half(&mut stripped, 46, 1);
    half(&mut stripped, 48, 0);
    half(&mut stripped, 50, 0xffff);
    assert!(elf::load(&stripped, &mut memory).is_ok());
    // NOBITS section metadata is equally irrelevant to PT_LOAD execution.
    let mut bytes = original;
    word(&mut bytes, section + 4, 8);
    word(&mut bytes, section + 16, u32::MAX);
    assert!(elf::load(&bytes, &mut memory).is_ok());
}

#[test]
fn records_mips_gp_metadata_without_fabricating_initial_registers() {
    let mut bytes = executable();
    half(&mut bytes, 44, 2);
    program_header(&mut bytes, 1, [0x7000_0000, 0x120, 0, 0, 24, 24, 0, 4]);
    word(&mut bytes, 0x120 + 20, 0x1234_5678);
    word(&mut bytes, 36, 0x2092_4001);
    let machine = Ps2::with_elf(&bytes).unwrap();
    let image = machine.executable().unwrap();
    assert_eq!(image.gp, Some(0x1234_5678));
    assert_eq!(image.flags, 0x2092_4001);
    assert_eq!(machine.cpu().pc, ENTRY);
    assert_eq!(machine.cpu().r, [0; 32]);
    assert_eq!(machine.instructions(), 0);
    half(&mut bytes, 44, 3);
    program_header(&mut bytes, 2, [0x7000_0000, 0x120, 0, 0, 24, 24, 0, 4]);
    assert!(Ps2::with_elf(&bytes).is_err());
}

#[test]
fn run_counts_only_retired_instructions_and_resumes_after_host_events() {
    let mut machine = Ps2::new(ENTRY);
    let program = [
        0x2401_0007,
        (0x12345 << 6) | 0x0c,
        (0x54321 << 6) | 0x0d,
        0x4c00_0000,
    ];
    for (index, opcode) in program.into_iter().enumerate() {
        machine
            .memory_mut()
            .write_u32(ENTRY + index as u32 * 4, opcode)
            .unwrap();
    }
    assert_eq!(machine.run(0).unwrap().reason, StopReason::BudgetExhausted);
    assert_eq!(machine.cpu().pc, ENTRY);
    assert_eq!(machine.run(1).unwrap().instructions, 1);
    assert_eq!(machine.cpu().r[1], 7);
    let event = machine.run(50).unwrap();
    assert_eq!(event.instructions, 1);
    assert_eq!(event.reason, StopReason::Syscall { code: 0x12345 });
    assert_eq!(machine.cpu().pc, ENTRY + 8);
    assert_eq!(machine.instructions(), 2);
    let event = machine.run(50).unwrap();
    assert_eq!(event.reason, StopReason::Break { code: 0x54321 });
    assert_eq!(event.instructions, 1);
    assert_eq!(machine.instructions(), 3);
    let before = machine.cpu().clone();
    assert!(
        matches!(machine.run(1), Err(CpuError::ReservedInstruction { pc, .. }) if pc == ENTRY + 12)
    );
    assert_eq!(machine.cpu(), &before);
    assert_eq!(machine.instructions(), 3);
}

#[test]
fn run_budget_is_per_call_and_does_not_swallow_a_later_fault() {
    let mut machine = Ps2::new(ENTRY);
    machine.memory_mut().write_u32(ENTRY, 0).unwrap();
    machine
        .memory_mut()
        .write_u32(ENTRY + 4, 0xffff_ffff)
        .unwrap();
    assert!(machine.run(2).is_err());
    assert_eq!(machine.instructions(), 1);
    assert_eq!(machine.cpu().pc, ENTRY + 4);
    machine.memory_mut().write_u32(ENTRY + 4, 0).unwrap();
    let result = machine.run(2).unwrap();
    assert_eq!(result.reason, StopReason::BudgetExhausted);
    assert_eq!(result.instructions, 2);
    assert_eq!(machine.instructions(), 3);
    assert_eq!(machine.cpu().pc, ENTRY + 12);
}
