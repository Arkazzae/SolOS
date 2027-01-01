use psp::elf::{LoadError, load};
use psp::memory::Memory;

const ENTRY: u32 = 0x0880_4000;

fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn word(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// One text segment with a BREAK instruction and a 12-byte BSS tail.
fn executable() -> Vec<u8> {
    let mut bytes = vec![0; 0x104];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 2);
    half(&mut bytes, 18, 8);
    word(&mut bytes, 20, 1);
    word(&mut bytes, 24, ENTRY);
    word(&mut bytes, 28, 52);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 1);
    word(&mut bytes, 52, 1);
    word(&mut bytes, 56, 0x100);
    word(&mut bytes, 60, ENTRY);
    word(&mut bytes, 68, 4);
    word(&mut bytes, 72, 16);
    word(&mut bytes, 76, 5);
    word(&mut bytes, 80, 0x100);
    word(&mut bytes, 0x100, 0x0000_000d);
    bytes
}

fn pbp(elf: &[u8]) -> Vec<u8> {
    let mut bytes = vec![0; 40];
    bytes[..4].copy_from_slice(b"\0PBP");
    word(&mut bytes, 4, 0x0001_0000);
    for index in 0..7 {
        word(&mut bytes, 8 + index * 4, 40);
    }
    word(&mut bytes, 36, 40 + elf.len() as u32);
    bytes.extend_from_slice(elf);
    bytes
}

fn sce(payload: &[u8], size: usize) -> Vec<u8> {
    let mut bytes = vec![0xa5; size];
    bytes[..4].copy_from_slice(b"~SCE");
    word(&mut bytes, 4, size as u32);
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn unwraps_bounded_sce_metadata_before_loading_or_preparing() {
    let bytes = executable_with_imports();
    let mut expected_memory = Memory::new();
    let expected = load(&mut expected_memory, &bytes).unwrap();
    for wrapped in [sce(&bytes, 8), sce(&bytes, 64), pbp(&sce(&bytes, 64))] {
        let mut memory = Memory::new();
        assert_eq!(load(&mut memory, &wrapped).unwrap(), expected);
        assert_eq!(
            memory.read(ENTRY, 0x380).unwrap(),
            expected_memory.read(ENTRY, 0x380).unwrap()
        );
        assert_eq!(psp::elf::prepare(&wrapped).unwrap().bytes(), bytes);
    }
}

#[test]
fn malformed_sce_headers_leave_live_memory_unchanged() {
    let valid = sce(&executable(), 64);
    let mut variants = Vec::new();
    for length in 0..8 {
        variants.push(valid[..length].to_vec());
    }
    for size in [0, 7, valid.len() as u32, u32::MAX] {
        let mut bytes = valid.clone();
        word(&mut bytes, 4, size);
        variants.push(bytes);
    }
    for bytes in variants {
        let mut memory = Memory::new();
        memory.fill(ENTRY, 16, 0xab).unwrap();
        assert!(load(&mut memory, &bytes).is_err());
        assert!(psp::elf::prepare(&bytes).is_err());
        assert_eq!(memory.read(ENTRY, 16).unwrap(), &[0xab; 16]);
    }
}

#[test]
fn loads_code_and_clears_only_the_segment_bss() {
    let mut memory = Memory::new();
    memory.fill(ENTRY - 1, 18, 0xff).unwrap();
    let result = load(&mut memory, &executable()).unwrap();
    assert_eq!(result.entry, ENTRY);
    assert_eq!(result.loaded_segments, 1);
    assert!(result.imports.is_empty());
    assert_eq!(result.gp, None);
    assert_eq!(result.segments.len(), 1);
    assert_eq!(result.segments[0].address, ENTRY);
    assert_eq!(result.segments[0].size, 16);
    assert_eq!(result.segments[0].flags, 5);
    assert_eq!(result.image_info.text_address, ENTRY);
    assert_eq!(result.image_info.text_size, 4);
    assert_eq!(result.image_info.bss_size, 12);
    assert_eq!(memory.read_u32(ENTRY).unwrap(), 0x0000_000d);
    for address in ENTRY + 4..ENTRY + 16 {
        assert_eq!(memory.read_u8(address).unwrap(), 0);
    }
    assert_eq!(memory.read_u8(ENTRY - 1).unwrap(), 0xff);
    assert_eq!(memory.read_u8(ENTRY + 16).unwrap(), 0xff);
}

fn executable_with_imports() -> Vec<u8> {
    let mut bytes = executable();
    bytes.resize(0x500, 0);
    word(&mut bytes, 68, 0x300);
    word(&mut bytes, 72, 0x380); // BSS is not a source for metadata or stubs.
    word(&mut bytes, 32, 0x400);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 3);
    half(&mut bytes, 50, 1);
    let names = b"\0.shstrtab\0.rodata.sceModuleInfo\0";
    bytes[0x480..0x480 + names.len()].copy_from_slice(names);
    word(&mut bytes, 0x428, 1); // Section 1: name string table.
    word(&mut bytes, 0x42c, 3);
    word(&mut bytes, 0x438, 0x480);
    word(&mut bytes, 0x43c, names.len() as u32);
    word(&mut bytes, 0x450, 11); // Section 2: sceModuleInfo at payload+0x40.
    word(&mut bytes, 0x454, 1);
    word(&mut bytes, 0x458, 2);
    word(&mut bytes, 0x45c, ENTRY + 0x40);
    word(&mut bytes, 0x460, 0x140);
    word(&mut bytes, 0x464, 52);
    word(&mut bytes, 0x16c, ENTRY + 0x80); // Module's stub_top/stub_end.
    word(&mut bytes, 0x160, ENTRY + 0x200); // Module's GP value.
    word(&mut bytes, 0x170, ENTRY + 0x94);
    word(&mut bytes, 0x180, ENTRY + 0xa0); // Import library name.
    bytes[0x188] = 5; // Legacy descriptor length, in words.
    half(&mut bytes, 0x18a, 2); // Two function imports.
    word(&mut bytes, 0x18c, ENTRY + 0xc0); // NID table.
    word(&mut bytes, 0x190, ENTRY + 0xe0); // Stub table.
    bytes[0x1a0..0x1a8].copy_from_slice(b"TestLib\0");
    word(&mut bytes, 0x1c0, 0x1234_5678);
    word(&mut bytes, 0x1c4, 0x9abc_def0);
    word(&mut bytes, 0x1e0, 0x03e0_0008);
    word(&mut bytes, 0x1e8, 0x03e0_0008);
    bytes
}

#[test]
fn exposes_psp_function_imports_without_changing_the_stubs() {
    let bytes = executable_with_imports();
    let mut memory = Memory::new();
    let result = load(&mut memory, &bytes).unwrap();
    assert_eq!(result.imports.len(), 2);
    assert_eq!(result.gp, Some(ENTRY + 0x200));
    assert_eq!(result.segments[0].size, 0x380); // Includes BSS, not just file data.
    assert_eq!(result.imports[0].library, "TestLib");
    assert_eq!(result.imports[0].nid, 0x1234_5678);
    assert_eq!(result.imports[0].stub, ENTRY + 0xe0);
    assert_eq!(result.imports[1].nid, 0x9abc_def0);
    assert_eq!(result.imports[1].stub, ENTRY + 0xe8);
    assert_eq!(memory.read_u32(ENTRY + 0xe0).unwrap(), 0x03e0_0008);
    assert_eq!(memory.read_u32(ENTRY + 0xe4).unwrap(), 0);
}

#[test]
fn allows_psp_module_without_imports() {
    let mut bytes = executable_with_imports();
    word(&mut bytes, 0x16c, 0);
    word(&mut bytes, 0x170, 0);
    let mut memory = Memory::new();
    assert!(load(&mut memory, &bytes).unwrap().imports.is_empty());
}

#[test]
fn finds_module_metadata_in_stripped_program_header() {
    let mut bytes = executable_with_imports();
    word(&mut bytes, 32, 0);
    half(&mut bytes, 46, 0);
    half(&mut bytes, 48, 0);
    half(&mut bytes, 50, 0);
    word(&mut bytes, 64, 0x140); // p_paddr names the module's file offset.
    let mut memory = Memory::new();
    let result = load(&mut memory, &bytes).unwrap();
    assert_eq!(result.gp, Some(ENTRY + 0x200));
    assert_eq!(result.imports.len(), 2);
}

fn executable_with_exports() -> Vec<u8> {
    let mut bytes = executable_with_imports();
    bytes[0x144..0x14f].copy_from_slice(b"TestModule\0");
    word(&mut bytes, 0x164, ENTRY + 0x100);
    word(&mut bytes, 0x168, ENTRY + 0x110);
    bytes[0x208] = 4; // Legacy export descriptor size in words.
    bytes[0x209] = 1; // One variable, following one function.
    half(&mut bytes, 0x20a, 1);
    word(&mut bytes, 0x20c, ENTRY + 0x140);
    word(&mut bytes, 0x240, 0xd632_acdb); // module_start.
    word(&mut bytes, 0x244, 0xf01d_73a7); // Variable NID (fixture targets BSS).
    word(&mut bytes, 0x248, ENTRY);
    word(&mut bytes, 0x24c, ENTRY + 0x350);
    bytes
}

#[test]
fn exposes_module_name_syslib_functions_and_bss_variable_exports() {
    let mut memory = Memory::new();
    let executable = load(&mut memory, &executable_with_exports()).unwrap();
    assert_eq!(executable.module_name.as_deref(), Some("TestModule"));
    assert_eq!(executable.exports.len(), 2);
    assert_eq!(executable.exports[0].library, None);
    assert_eq!(executable.exports[0].nid, 0xd632_acdb);
    assert_eq!(executable.exports[0].address, ENTRY);
    assert!(!executable.exports[0].is_variable);
    assert_eq!(executable.exports[1].address, ENTRY + 0x350);
    assert!(executable.exports[1].is_variable);
}

#[test]
fn exposes_named_libraries_and_deduplicates_identical_export_descriptors() {
    let mut bytes = executable_with_exports();
    word(&mut bytes, 0x200, ENTRY + 0x160);
    bytes[0x260..0x267].copy_from_slice(b"LibFoo\0");
    let descriptor = bytes[0x200..0x210].to_vec();
    bytes[0x210..0x220].copy_from_slice(&descriptor);
    word(&mut bytes, 0x168, ENTRY + 0x120);
    let mut memory = Memory::new();
    let executable = load(&mut memory, &bytes).unwrap();
    assert_eq!(executable.exports.len(), 2);
    assert_eq!(executable.exports[0].library.as_deref(), Some("LibFoo"));
}

#[test]
fn rejects_malformed_exports_without_partly_loading_the_module() {
    let mut memory = Memory::new();
    memory.write_u32(ENTRY, 0xfeed_beef).unwrap();
    for (at, value) in [
        (0x164, ENTRY + 0x120), // Reversed descriptor range.
        (0x168, ENTRY + 0x10c), // Truncated descriptor.
        (0x200, 0xffff_fffc),   // Invalid library name.
        (0x20c, ENTRY + 0x300), // Symbol table is BSS.
        (0x20c, ENTRY + 0x141), // Unaligned symbol table.
        (0x248, ENTRY + 0x350), // Function points into BSS.
        (0x248, ENTRY + 1),     // Function is not instruction-aligned.
        (0x24c, ENTRY + 0x380), // Variable points beyond allocated memory.
    ] {
        let mut bytes = executable_with_exports();
        word(&mut bytes, at, value);
        assert!(load(&mut memory, &bytes).is_err(), "field {at:#x}");
        assert_eq!(memory.read_u32(ENTRY).unwrap(), 0xfeed_beef);
    }
    let mut bytes = executable_with_exports();
    bytes[0x208] = 6;
    assert!(matches!(
        load(&mut memory, &bytes),
        Err(LoadError::Unsupported(_))
    ));
}

#[test]
fn five_word_export_descriptors_extend_variable_counts_and_can_mix_with_legacy() {
    let mut bytes = executable_with_exports();
    let original = bytes[0x200..0x210].to_vec();
    bytes[0x210..0x220].copy_from_slice(&original);
    bytes[0x218] = 5;
    bytes[0x219] = 0;
    half(&mut bytes, 0x220, 1); // Extended count, replaces the old zero count.
    bytes[0x222] = 2; // LIBCCC's observed linkage metadata.
    word(&mut bytes, 0x168, ENTRY + 0x124);
    let mut memory = Memory::new();
    let result = load(&mut memory, &bytes).unwrap();
    assert_eq!(result.exports.len(), 2); // Identical mixed descriptors deduplicate.
    assert!(result.exports[1].is_variable);
    // Truncating the extension cannot partly copy an earlier valid segment.
    word(&mut bytes, 0x168, ENTRY + 0x120);
    memory.write_u32(ENTRY, 0xfeed_beef).unwrap();
    assert!(load(&mut memory, &bytes).is_err());
    assert_eq!(memory.read_u32(ENTRY).unwrap(), 0xfeed_beef);
}

#[test]
fn rejects_conflicting_export_aliases_and_unterminated_module_name() {
    let mut bytes = executable_with_exports();
    let descriptor = bytes[0x200..0x210].to_vec();
    bytes[0x210..0x220].copy_from_slice(&descriptor);
    word(&mut bytes, 0x168, ENTRY + 0x120);
    let symbols = bytes[0x240..0x250].to_vec();
    bytes[0x280..0x290].copy_from_slice(&symbols);
    word(&mut bytes, 0x21c, ENTRY + 0x180);
    word(&mut bytes, 0x288, ENTRY + 4);
    let mut memory = Memory::new();
    assert!(load(&mut memory, &bytes).is_err());
    let mut bytes = executable_with_exports();
    bytes[0x144..0x160].fill(b'x');
    assert!(load(&mut memory, &bytes).is_err());
}

#[test]
fn fixed_address_executable_entry_remains_strict_with_module_metadata() {
    let mut memory = Memory::new();
    memory.write_u32(ENTRY, 0xfeed_beef).unwrap();
    for sentinel in [0, u32::MAX] {
        let mut bytes = executable_with_exports();
        word(&mut bytes, 24, sentinel);
        assert!(load(&mut memory, &bytes).is_err());
        assert_eq!(memory.read_u32(ENTRY).unwrap(), 0xfeed_beef);
    }
}

#[test]
fn rejects_malformed_imports_before_writing_any_segment() {
    let mut memory = Memory::new();
    memory.write_u32(ENTRY, 0xfeed_beef).unwrap();
    for (at, value) in [
        (0x464, 51),            // Truncated module info.
        (0x45c, ENTRY + 0x300), // Module info points into BSS.
        (0x460, 0x144),         // Section and segment disagree on file location.
        (0x16c, ENTRY + 0x98),  // Reversed import range.
        (0x170, ENTRY + 0x90),  // Descriptor is only 16 bytes.
        (0x180, 0xffff_fffc),   // Invalid library name pointer.
        (0x18c, ENTRY + 0x2fc), // NID table crosses into BSS.
        (0x18c, ENTRY + 0xc1),  // Unaligned NID table.
        (0x190, ENTRY + 0x300), // Stub table points into BSS.
        (0x190, ENTRY + 0x2fc), // Stub table crosses into BSS.
        (0x190, ENTRY + 0xe1),  // Unaligned code.
        (0x1c4, 0x1234_5678),   // Duplicate library/NID pair.
    ] {
        let mut bytes = executable_with_imports();
        word(&mut bytes, at, value);
        assert!(load(&mut memory, &bytes).is_err(), "field {at:#x}");
        assert_eq!(memory.read_u32(ENTRY).unwrap(), 0xfeed_beef);
    }
}

#[test]
fn rejects_unsupported_import_layouts_and_variables() {
    let mut memory = Memory::new();
    for (at, value) in [(0x188, 6), (0x189, 1)] {
        let mut bytes = executable_with_imports();
        bytes[at] = value;
        assert!(matches!(
            load(&mut memory, &bytes),
            Err(LoadError::Unsupported(_))
        ));
    }
}

#[test]
fn rejects_unterminated_import_library_and_section_names() {
    let mut memory = Memory::new();
    let mut bytes = executable_with_imports();
    bytes[0x1a0..0x2a0].fill(b'x');
    assert!(load(&mut memory, &bytes).is_err());
    let mut bytes = executable_with_imports();
    bytes[0x480..].fill(b'x');
    assert!(load(&mut memory, &bytes).is_err());
}

#[test]
fn rejects_reused_or_overlapping_import_stub_tables() {
    let mut memory = Memory::new();
    for stub in [ENTRY + 0xe0, ENTRY + 0xe4] {
        let mut bytes = executable_with_imports();
        word(&mut bytes, 0x170, ENTRY + 0xa8); // A second descriptor.
        let descriptor = bytes[0x180..0x194].to_vec();
        bytes[0x194..0x1a8].copy_from_slice(&descriptor);
        // Move the name since the second descriptor occupies its old place.
        bytes[0x1b0..0x1b8].copy_from_slice(b"TestLib\0");
        word(&mut bytes, 0x180, ENTRY + 0xb0);
        word(&mut bytes, 0x194, ENTRY + 0xb0);
        half(&mut bytes, 0x19e, 1);
        word(&mut bytes, 0x1a0, ENTRY + 0xc8);
        word(&mut bytes, 0x1a4, stub);
        word(&mut bytes, 0x1c8, 0xdead_beef);
        assert!(load(&mut memory, &bytes).is_err(), "stub {stub:#x}");
    }
}

#[test]
fn unwraps_pbp_data_psp_only() {
    let mut bytes = pbp(&executable());
    bytes.extend_from_slice(b"PSAR contents are not part of the ELF");
    let mut memory = Memory::new();
    let result = load(&mut memory, &bytes).unwrap();
    assert_eq!(result.entry, ENTRY);
    assert_eq!(memory.read_u32(ENTRY).unwrap(), 13);
}

#[test]
fn rejects_every_truncated_header_without_panicking() {
    let bytes = executable();
    let mut memory = Memory::new();
    for size in 0..84 {
        assert!(load(&mut memory, &bytes[..size]).is_err(), "size {size}");
    }
    let bytes = pbp(&bytes);
    for size in 4..40 {
        assert!(
            load(&mut memory, &bytes[..size]).is_err(),
            "PBP size {size}"
        );
    }
}

#[test]
fn rejects_foreign_encoding_machine_and_relocatable_modules() {
    let mut memory = Memory::new();
    for (at, value) in [(4, 2), (5, 2)] {
        let mut bytes = executable();
        bytes[at] = value;
        assert!(matches!(
            load(&mut memory, &bytes),
            Err(LoadError::Unsupported(_))
        ));
    }
    for (at, value) in [(16, 1), (16, 3), (18, 40)] {
        let mut bytes = executable();
        half(&mut bytes, at, value);
        assert!(matches!(
            load(&mut memory, &bytes),
            Err(LoadError::Unsupported(_))
        ));
    }
    assert!(matches!(
        load(&mut memory, b"~PSP"),
        Err(LoadError::Invalid(_))
    ));
    let mut unsupported = vec![0; 0x150];
    unsupported[..4].copy_from_slice(b"~PSP");
    word(&mut unsupported, 0x2c, 0x150);
    // Tag zero is supported; an unauthenticated envelope remains invalid,
    // both directly and inside PBP. A genuinely unknown tag is unsupported.
    assert!(matches!(
        load(&mut memory, &unsupported),
        Err(LoadError::Invalid(_))
    ));
    assert!(matches!(
        load(&mut memory, &pbp(&unsupported)),
        Err(LoadError::Invalid(_))
    ));
    word(&mut unsupported, 0xd0, 0xdead_beef);
    assert!(matches!(
        load(&mut memory, &unsupported),
        Err(LoadError::Unsupported(_))
    ));
    assert!(matches!(
        load(&mut memory, &pbp(&unsupported)),
        Err(LoadError::Unsupported(_))
    ));
}

#[test]
fn rejects_invalid_sizes_offsets_and_alignments() {
    let mut memory = Memory::new();
    // Segment file offset, file size, memory size, and alignment.
    for (at, value) in [(56, u32::MAX), (68, 17), (72, 3), (80, 3)] {
        let mut bytes = executable();
        word(&mut bytes, at, value);
        assert!(
            load(&mut memory, &bytes).is_err(),
            "field {at} = {value:#x}"
        );
    }
    let mut bytes = executable();
    word(&mut bytes, 28, u32::MAX);
    half(&mut bytes, 44, 0xfffe);
    assert!(load(&mut memory, &bytes).is_err());
}

#[test]
fn loads_psp_segment_with_incongruent_file_and_memory_alignment() {
    // A fixed-address BOOT.BIN layout observed in Patapon: the payload starts
    // immediately after the ELF and one program header, at file offset 0x54.
    let mut bytes = executable();
    bytes.truncate(0x58);
    word(&mut bytes, 56, 0x54);
    word(&mut bytes, 80, 0x10);
    word(&mut bytes, 0x54, 0x0000_000d);
    let mut memory = Memory::new();
    assert_eq!(load(&mut memory, &bytes).unwrap().entry, ENTRY);
    assert_eq!(memory.read_u32(ENTRY).unwrap(), 13);
}

#[test]
fn restricts_segments_to_canonical_user_ram() {
    let mut memory = Memory::new();
    for address in [
        0x0800_0000,
        0x0400_0000,
        0x4880_4000,
        0x0a00_0000,
        0xffff_fffc,
    ] {
        let mut bytes = executable();
        word(&mut bytes, 60, address);
        word(&mut bytes, 24, address);
        word(&mut bytes, 80, 1);
        assert!(load(&mut memory, &bytes).is_err(), "address {address:#x}");
    }
    let mut bytes = executable();
    word(&mut bytes, 60, 0x09ff_fffc);
    word(&mut bytes, 24, 0x09ff_fffc);
    word(&mut bytes, 80, 1);
    assert!(load(&mut memory, &bytes).is_err()); // BSS crosses RAM end.
}

#[test]
fn requires_entry_in_file_backed_executable_instructions() {
    let mut memory = Memory::new();
    for entry in [ENTRY - 4, ENTRY + 1, ENTRY + 4, ENTRY + 16] {
        let mut bytes = executable();
        word(&mut bytes, 24, entry);
        assert!(load(&mut memory, &bytes).is_err(), "entry {entry:#x}");
    }
    let mut bytes = executable();
    word(&mut bytes, 76, 6); // Read/write, not executable.
    assert!(load(&mut memory, &bytes).is_err());
}

#[test]
fn malformed_second_segment_does_not_write_first_segment() {
    let mut bytes = executable();
    half(&mut bytes, 44, 2);
    word(&mut bytes, 84, 1);
    word(&mut bytes, 88, u32::MAX); // Invalid file range in second header.
    word(&mut bytes, 92, ENTRY + 0x100);
    word(&mut bytes, 100, 4);
    word(&mut bytes, 104, 4);
    word(&mut bytes, 108, 6);
    word(&mut bytes, 112, 1);
    let mut memory = Memory::new();
    memory.write_u32(ENTRY, 0xfeed_beef).unwrap();
    assert!(load(&mut memory, &bytes).is_err());
    assert_eq!(memory.read_u32(ENTRY).unwrap(), 0xfeed_beef);
}

#[test]
fn rejects_overlapping_load_segments() {
    let mut bytes = executable();
    half(&mut bytes, 44, 2);
    let first = bytes[52..84].to_vec();
    bytes[84..116].copy_from_slice(&first);
    word(&mut bytes, 92, ENTRY + 4);
    word(&mut bytes, 112, 1);
    let mut memory = Memory::new();
    assert!(load(&mut memory, &bytes).is_err());
}

#[test]
fn rejects_dynamic_tls_and_unknown_segments() {
    let mut memory = Memory::new();
    for kind in [2, 3, 5, 7, 0x7000_00a0, 0xfeed_face] {
        let mut bytes = executable();
        half(&mut bytes, 44, 2);
        word(&mut bytes, 84, kind);
        assert!(matches!(
            load(&mut memory, &bytes),
            Err(LoadError::Unsupported(_))
        ));
    }
}

#[test]
fn permits_metadata_program_headers_without_loading_them() {
    let mut bytes = executable();
    half(&mut bytes, 44, 2);
    word(&mut bytes, 84, 0x6474_e551); // GNU_STACK, no data or emulated mapping.
    let mut memory = Memory::new();
    assert_eq!(load(&mut memory, &bytes).unwrap().loaded_segments, 1);
}

#[test]
fn checks_section_table_and_rejects_pending_relocations() {
    let mut memory = Memory::new();
    for kind in [4, 6, 9, 0x7000_00a0, 0x7000_00a1] {
        let mut bytes = executable();
        bytes.resize(0x150, 0);
        word(&mut bytes, 32, 0x128);
        half(&mut bytes, 46, 40);
        half(&mut bytes, 48, 1);
        word(&mut bytes, 0x12c, kind);
        word(&mut bytes, 0x138, 0x120);
        word(&mut bytes, 0x13c, 8);
        assert!(matches!(
            load(&mut memory, &bytes),
            Err(LoadError::Unsupported(_))
        ));
    }
    let mut bytes = executable();
    word(&mut bytes, 32, u32::MAX);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 1);
    assert!(load(&mut memory, &bytes).is_err());
}

#[test]
fn accepts_empty_relocation_metadata_in_fixed_address_boot_binary() {
    let mut bytes = executable();
    bytes.resize(0x150, 0);
    word(&mut bytes, 32, 0x128);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 1);
    word(&mut bytes, 0x12c, 9); // SHT_REL with zero size: no relocation records.
    word(&mut bytes, 0x138, 0x150);
    let mut memory = Memory::new();
    assert_eq!(load(&mut memory, &bytes).unwrap().entry, ENTRY);
    assert_eq!(memory.read_u32(ENTRY).unwrap(), 13);
}

#[test]
fn rejects_bad_pbp_offsets_empty_data_and_unknown_version() {
    let mut memory = Memory::new();
    for (at, value) in [(4, 0), (8, 39), (12, 41), (32, u32::MAX), (36, 40)] {
        let mut bytes = pbp(&executable());
        word(&mut bytes, at, value);
        assert!(load(&mut memory, &bytes).is_err(), "PBP field {at}");
    }
}

#[test]
fn restored_player_continues_across_vblank_with_live_display_imports() {
    // The browser's PSP ISO test uses the same homebrew executable.
    use psp::host::player::Player;
    let mut image = executable_with_imports();
    image.truncate(0x300);
    word(&mut image, 32, 0);
    word(&mut image, 44, 1);
    word(&mut image, 48, 0);
    word(&mut image, 64, 0x140);
    word(&mut image, 68, 0x200);
    word(&mut image, 72, 0x200);
    word(&mut image, 0x160, ENTRY + 0x100);
    image[0x144..0x147].copy_from_slice(b"Sol");
    image[0x1a0..0x1ab].copy_from_slice(b"sceDisplay\0");
    word(&mut image, 0x1c0, 0x289d_82fe);
    word(&mut image, 0x1c4, 0x984c_27e7);
    let call = |offset: u32| 0x0c00_0000u32 | ((ENTRY + offset) >> 2);
    for (i, op) in [
        0x3c10_0400, 0x0200_2021, 0x2405_0200, 0x2406_0003, 0x2407_0000,
        call(0xe0), 0, 0x2411_0000, // SetFrameBuf, initialise counter.
        0x2631_0020, 0xae11_0000, call(0xe8), 0, 0x1000_fffb, 0, // Red += 32, wait for vblank, repeat.
    ].into_iter().enumerate() {
        word(&mut image, 0x100 + i * 4, op);
    }
    let boot = || Player::new(psp::Psp::boot_elf(&image).unwrap()).unwrap();
    let mut live = boot();
    live.run_frame(0, (128, 128)).unwrap();
    assert_ne!(live.picture[0], 0);
    let first = live.picture[0];
    let state = live.save_state();
    live.run_frame(0, (128, 128)).unwrap();
    assert!(live.picture[0] > first);
    let mut restored = boot();
    restored.load_state(&state).unwrap();
    assert_eq!(restored.picture[0], first);
    restored.run_frame(0, (128, 128)).unwrap();
    assert!(live.picture == restored.picture);
    assert_eq!(live.sound, restored.sound);
}
