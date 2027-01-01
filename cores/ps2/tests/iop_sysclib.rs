use ps2::{
    Memory,
    iop::Iop,
    iop_sysclib::{
        CTYPE_TABLE_ADDRESS, CTYPE_TABLE_BYTES, ImportError, MAX_WORK_BYTES, initialize, invoke,
    },
};

fn cpu() -> Iop {
    let mut cpu = Iop::new(0x8000_1234);
    cpu.r[2] = 0xface_cafe;
    cpu.r[3] = 0x1234_5678;
    cpu.r[31] = 0x8000_5678;
    cpu.hi = 0x1111;
    cpu.lo = 0x2222;
    cpu.steps = 77;
    cpu
}
fn args(cpu: &mut Iop, values: &[u32]) {
    for (index, &value) in values.iter().enumerate() {
        cpu.r[4 + index] = value;
    }
}
fn put(memory: &mut Memory, offset: u32, bytes: &[u8]) {
    memory.load(0x1c00_0000 | offset, bytes).unwrap();
}
fn get(memory: &Memory, offset: u32, len: usize) -> Vec<u8> {
    memory.read(0x1c00_0000 | offset, len).unwrap().to_vec()
}

#[test]
fn memcpy_uses_iop_ram_not_ee_ram_and_preserves_the_return_pointer_alias() {
    let mut memory = Memory::new();
    memory.load(0x1000, b"wrongEE").unwrap();
    put(&mut memory, 0x1000, b"IOPdata");
    put(&mut memory, 0x2000, b"........!");
    let mut cpu = cpu();
    args(&mut cpu, &[0xa040_2000, 0x8000_1000, 7]);
    let mut registers = cpu.r;
    registers[2] = 0xa040_2000;
    let control = (cpu.pc, cpu.next_pc, cpu.steps, cpu.hi, cpu.lo, cpu.status);
    invoke(12, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x2000, 9), b"IOPdata.!");
    assert_eq!(memory.read(0x1000, 7).unwrap(), b"wrongEE");
    assert_eq!(cpu.r, registers);
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.steps, cpu.hi, cpu.lo, cpu.status),
        control
    );
}

#[test]
fn copies_can_cross_real_ram_mirror_boundaries_in_either_direction() {
    let mut memory = Memory::new();
    let bytes: Vec<u8> = (0..24).collect();
    put(&mut memory, 0x1000, &bytes);
    let mut cpu = cpu();
    args(&mut cpu, &[0xa01f_fff8, 0x1000, 24]);
    invoke(12, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x1f_fff8, 8), bytes[..8]);
    assert_eq!(get(&memory, 0, 16), bytes[8..]);
    args(&mut cpu, &[0x3000, 0x803f_fff8, 24]);
    invoke(12, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x3000, 24), bytes);
    assert_eq!(cpu.r[2], 0x3000);
}

#[test]
fn memmove_handles_both_overlap_directions_and_distinct_aliases_of_same_ram() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"abcdefgh");
    args(&mut cpu, &[0xa000_0102, 0x8000_0100, 6]);
    invoke(13, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"ababcdef");
    assert_eq!(cpu.r[2], 0xa000_0102);
    put(&mut memory, 0x100, b"abcdefgh");
    args(&mut cpu, &[0x8000_0100, 0xa020_0102, 6]);
    invoke(13, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"cdefghgh");
}

#[test]
fn bcopy_and_bzero_have_source_first_void_abi_and_real_memory_effects() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"abcdefgh");
    args(&mut cpu, &[0x100, 0x102, 6]);
    invoke(16, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"ababcdef");
    assert_eq!(cpu.r[2], 0xface_cafe);
    args(&mut cpu, &[0xa000_0101, 3]);
    invoke(17, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"a\0\0\0cdef");
    assert_eq!(cpu.r[2], 0xface_cafe);
}

#[test]
fn memset_and_memchr_convert_int_arguments_to_unsigned_bytes() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"........!");
    args(&mut cpu, &[0x8000_0100, 0x1234_ffab, 8]);
    invoke(14, &mut cpu, &mut memory).unwrap();
    assert_eq!(
        get(&memory, 0x100, 9),
        [0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, b'!']
    );
    assert_eq!(cpu.r[2], 0x8000_0100);
    args(&mut cpu, &[0xa000_0100, 0xffff_ffab, 9]);
    invoke(10, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 0xa000_0100);
    args(&mut cpu, &[0x100, u32::from(b'!'), 8]);
    invoke(10, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 0);
    args(&mut cpu, &[0x100, u32::from(b'!'), 9]);
    invoke(10, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 0x108);
}

#[test]
fn memcmp_and_bcmp_return_unsigned_byte_differences_with_signed_iop_results() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, &[1, 0x80, 0xff]);
    put(&mut memory, 0x200, &[1, 0x80, 1]);
    for ordinal in [11, 15] {
        args(&mut cpu, &[0x100, 0x200, 3]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 254);
        args(&mut cpu, &[0x200, 0x100, 3]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2] as i32, -254);
        args(&mut cpu, &[0x100, 0x200, 2]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 0);
    }
}

#[test]
fn strlen_and_strcpy_handle_scratch_alias_and_nul_at_the_last_mapped_byte() {
    let mut memory = Memory::new();
    memory.load(0x1f80_03f8, b"scratch\0").unwrap();
    let mut cpu = cpu();
    args(&mut cpu, &[0x9f80_03f8]);
    invoke(27, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 7);
    args(&mut cpu, &[0xa000_2000, 0xbf80_03f8]);
    invoke(23, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x2000, 8), b"scratch\0");
    assert_eq!(cpu.r[2], 0xa000_2000);
    put(&mut memory, 0x3000, b"other\0");
    args(&mut cpu, &[0x9f80_0000, 0x3000]);
    invoke(23, &mut cpu, &mut memory).unwrap();
    assert_eq!(memory.read(0xbf80_0000, 6).unwrap(), b"other\0");
}

#[test]
fn string_searches_include_the_terminator_and_preserve_pointer_aliases() {
    let mut memory = Memory::new();
    put(&mut memory, 0x100, b"banana\0");
    let mut cpu = cpu();
    for (ordinal, expected) in [(21, 1), (25, 1), (26, 5), (32, 5)] {
        args(&mut cpu, &[0xa020_0100, u32::from(b'a')]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 0xa020_0100 + expected);
        args(&mut cpu, &[0x8000_0100, 0]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 0x8000_0106);
        args(&mut cpu, &[0x100, u32::from(b'z')]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 0);
    }
}

#[test]
fn case_conversion_strstr_and_the_span_functions_follow_the_c_library() {
    let mut memory = Memory::new();
    put(&mut memory, 0x100, b"the banana split\0");
    put(&mut memory, 0x200, b"nan\0");
    put(&mut memory, 0x210, b"\0");
    put(&mut memory, 0x220, b"xyz\0");
    put(&mut memory, 0x230, b"th \0");
    put(&mut memory, 0x240, b"ps\0");
    put(&mut memory, 0x300, b"4096x\0");
    let mut cpu = cpu();
    let mut run = |ordinal: u16, values: &[u32]| {
        args(&mut cpu, values);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        cpu.r[2]
    };
    assert_eq!(run(6, &[u32::from(b'q')]), u32::from(b'Q'));
    assert_eq!(run(6, &[u32::from(b'Q')]), u32::from(b'Q'));
    assert_eq!(run(7, &[u32::from(b'Q')]), u32::from(b'q'));
    assert_eq!(run(7, &[u32::from(b'7')]), u32::from(b'7'));
    // strstr: the match, the whole string for an empty needle, and no match.
    assert_eq!(run(34, &[0x8000_0100, 0x200]), 0x8000_0100 + 6);
    assert_eq!(run(34, &[0x100, 0x210]), 0x100);
    assert_eq!(run(34, &[0x100, 0x220]), 0);
    // strspn counts what is in the set, strcspn what is not.
    assert_eq!(run(33, &[0x100, 0x230]), 2);
    assert_eq!(run(24, &[0x100, 0x240]), 11);
    assert_eq!(run(24, &[0x100, 0x210]), 16);
    assert_eq!(run(33, &[0x100, 0x220]), 0);
    // strpbrk finds the first byte of the set, or none.
    assert_eq!(run(31, &[0x100, 0x240]), 0x100 + 11);
    assert_eq!(run(31, &[0x100, 0x220]), 0);
    // strtoul reads a number as strtol does.
    assert_eq!(run(38, &[0x300, 0, 10]), 4096);
}

#[test]
fn strcmp_and_strncmp_stop_at_nul_difference_or_bound_without_unneeded_dereference() {
    let mut memory = Memory::new();
    put(&mut memory, 0x100, b"ab\x80\0x");
    put(&mut memory, 0x200, b"ab\x7f\0y");
    let mut cpu = cpu();
    args(&mut cpu, &[0x100, 0x200]);
    invoke(22, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 1);
    args(&mut cpu, &[0x100, 0x200, 2]);
    invoke(29, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 0);
    put(&mut memory, 0x200, b"ab\x80\0y");
    args(&mut cpu, &[0x100, 0x200, 5]);
    invoke(29, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 0);
    // The first difference at the last scratch byte needs no following byte.
    memory.load(0x1f80_03ff, b"a").unwrap();
    put(&mut memory, 0x300, b"b\0");
    args(&mut cpu, &[0x1f80_03ff, 0x300]);
    invoke(22, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2] as i32, -1);
}

#[test]
fn strncpy_truncates_without_nul_or_pads_the_entire_remaining_destination() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"abcdef\0");
    put(&mut memory, 0x200, b"!!!!!!!!!!");
    args(&mut cpu, &[0x200, 0x100, 3]);
    invoke(30, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x200, 10), b"abc!!!!!!!");
    assert_eq!(cpu.r[2], 0x200);
    put(&mut memory, 0x100, b"ab\0");
    args(&mut cpu, &[0x8000_0200, 0x100, 8]);
    invoke(30, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x200, 10), b"ab\0\0\0\0\0\0!!");
    assert_eq!(cpu.r[2], 0x8000_0200);
    memory.load(0x1f80_03fd, b"xyz").unwrap();
    args(&mut cpu, &[0x200, 0x1f80_03fd, 3]);
    invoke(30, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x200, 3), b"xyz");
}

#[test]
fn concatenation_appends_real_bytes_and_always_terminates_bounded_prefixes() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"ab\0.........");
    put(&mut memory, 0x200, b"cdef\0");
    args(&mut cpu, &[0xa000_0100, 0x200]);
    invoke(20, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"abcdef\0.");
    assert_eq!(cpu.r[2], 0xa000_0100);
    put(&mut memory, 0x100, b"ab\0.........");
    args(&mut cpu, &[0x100, 0x200, 2]);
    invoke(28, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"abcd\0...");
    args(&mut cpu, &[0x100, 0xffff_ffff, 0]);
    invoke(28, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x100, 8), b"abcd\0...");
}

#[test]
fn zero_length_memory_operations_do_not_dereference_invalid_pointers() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    for (ordinal, arguments, expected) in [
        (10, [0xffff_ffff, 0, 0], 0),
        (11, [0xffff_ffff, 0xffff_ffff, 0], 0),
        (12, [0xffff_ffff, 0xffff_ffff, 0], u32::MAX),
        (13, [0xffff_ffff, 0xffff_ffff, 0], u32::MAX),
        (14, [0xffff_ffff, 0x1234, 0], u32::MAX),
        (29, [0xffff_ffff, 0xffff_ffff, 0], 0),
        (30, [0xffff_ffff, 0xffff_ffff, 0], u32::MAX),
    ] {
        args(&mut cpu, &arguments);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], expected, "ordinal{ordinal}");
    }
}

#[test]
fn unsupported_imports_are_explicit_and_preserve_all_cpu_and_memory_state() {
    let mut memory = Memory::new();
    put(&mut memory, 0x100, b"sentinel");
    let mut cpu = cpu();
    args(&mut cpu, &[0x100, 0x200, 7, 0x300]);
    let before = format!("{cpu:?}");
    for ordinal in [0, 4, 18, 19, 35, 42, 43, 44, u16::MAX] {
        assert_eq!(
            invoke(ordinal, &mut cpu, &mut memory),
            Err(ImportError::Unsupported {
                ordinal,
                args: [0x100, 0x200, 7, 0x300]
            })
        );
        assert_eq!(format!("{cpu:?}"), before);
        assert_eq!(get(&memory, 0x100, 8), b"sentinel");
    }
}

#[test]
fn ctype_initialization_owns_only_its_reserved_table_and_returns_real_pointer() {
    let mut memory = Memory::new();
    put(
        &mut memory,
        CTYPE_TABLE_ADDRESS - 1,
        &vec![0xab; CTYPE_TABLE_BYTES + 2],
    );
    initialize(&mut memory).unwrap();
    assert_eq!(get(&memory, CTYPE_TABLE_ADDRESS - 1, 1), [0xab]);
    assert_eq!(
        get(&memory, CTYPE_TABLE_ADDRESS + CTYPE_TABLE_BYTES as u32, 1),
        [0xab]
    );
    let mut cpu = cpu();
    let mut expected = cpu.clone();
    expected.r[2] = CTYPE_TABLE_ADDRESS;
    invoke(9, &mut cpu, &mut memory).unwrap();
    assert_eq!(format!("{cpu:?}"), format!("{expected:?}"));
    // The pointer accesses the same real data through physical/KSEG aliases.
    assert_eq!(
        get(&memory, CTYPE_TABLE_ADDRESS + u32::from(b'A'), 1),
        [0x41]
    );
    args(&mut cpu, &[0xa000_c100 + u32::from(b'A'), 0x63, 1]);
    invoke(14, &mut cpu, &mut memory).unwrap();
    args(&mut cpu, &[u32::from(b'A')]);
    invoke(8, &mut cpu, &mut memory).unwrap();
    assert_eq!(
        cpu.r[2], 0x63,
        "lookup reads actual guest-writable table, not a host predicate"
    );
}

#[test]
fn ctype_ascii_masks_match_the_sdk_abi_and_preserve_non_result_state() {
    let mut memory = Memory::new();
    initialize(&mut memory).unwrap();
    let mut cpu = cpu();
    for (character, mask) in [
        (0, 0x20),
        (8, 0x20),
        (9, 0x08),
        (10, 0x08),
        (13, 0x08),
        (14, 0x20),
        (31, 0x20),
        (32, 0x18),
        (b'!' as u32, 0x10),
        (b'0' as u32, 0x04),
        (b'9' as u32, 0x04),
        (b':' as u32, 0x10),
        (b'A' as u32, 0x41),
        (b'F' as u32, 0x41),
        (b'G' as u32, 0x01),
        (b'Z' as u32, 0x01),
        (b'[' as u32, 0x10),
        (b'a' as u32, 0x42),
        (b'f' as u32, 0x42),
        (b'g' as u32, 0x02),
        (b'z' as u32, 0x02),
        (b'~' as u32, 0x10),
        (127, 0x20),
    ] {
        args(&mut cpu, &[character]);
        let mut expected = cpu.clone();
        expected.r[2] = mask;
        invoke(8, &mut cpu, &mut memory).unwrap();
        assert_eq!(
            format!("{cpu:?}"),
            format!("{expected:?}"),
            "character={character}"
        );
    }
}

#[test]
fn ctype_char_argument_truncates_and_native_high_bytes_have_no_eof_slot() {
    let mut memory = Memory::new();
    initialize(&mut memory).unwrap();
    let mut cpu = cpu();
    for character in 128..256 {
        args(&mut cpu, &[character]);
        invoke(8, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 0, "native high-byte profile {character}");
    }
    for character in [u32::MAX, 0xffff_ff80, 0x100, 0x141] {
        args(&mut cpu, &[character]);
        invoke(8, &mut cpu, &mut memory).unwrap();
        assert_eq!(
            cpu.r[2],
            match character as u8 {
                0 => 0x20,
                b'A' => 0x41,
                _ => 0,
            }
        );
    }
}

#[test]
fn invalid_source_or_destination_never_leaves_partial_writes_or_touches_mmio() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    memory.iop_hardware.interrupt_control = 1;
    for pointer in [
        0x0080_0000,
        0x1c00_0100,
        0x2000_0100,
        0xc000_0100,
        0x1f80_1078,
        0xbfc0_0000,
        u32::MAX,
    ] {
        put(&mut memory, 0x100, b"sentinel");
        args(&mut cpu, &[0x100, pointer, 8]);
        let before = format!("{cpu:?}");
        assert!(matches!(
            invoke(12, &mut cpu, &mut memory),
            Err(ImportError::InvalidMemory { ordinal: 12, .. })
        ));
        assert_eq!(format!("{cpu:?}"), before);
        assert_eq!(get(&memory, 0x100, 8), b"sentinel");
        args(&mut cpu, &[pointer, 0x100, 8]);
        let before = format!("{cpu:?}");
        assert!(invoke(12, &mut cpu, &mut memory).is_err());
        assert_eq!(format!("{cpu:?}"), before);
        assert_eq!(get(&memory, 0x100, 8), b"sentinel");
    }
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
}

#[test]
fn the_final_ram_and_scratch_edges_are_checked_before_any_destination_mutation() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"12345");
    put(&mut memory, 0x1f_fffc, b"xxxx");
    args(&mut cpu, &[0x007f_fffc, 0x100, 5]);
    let before = format!("{cpu:?}");
    assert!(invoke(12, &mut cpu, &mut memory).is_err());
    assert_eq!(get(&memory, 0x1f_fffc, 4), b"xxxx");
    assert_eq!(format!("{cpu:?}"), before);
    args(&mut cpu, &[0x007f_fffc, 0x100, 4]);
    invoke(12, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x1f_fffc, 4), b"1234");
    memory.load(0x1f80_03ff, b"!").unwrap();
    args(&mut cpu, &[0xbf80_03ff, 0x100, 2]);
    assert!(invoke(12, &mut cpu, &mut memory).is_err());
    assert_eq!(memory.read(0x1f80_03ff, 1).unwrap(), b"!");
}

#[test]
fn unterminated_or_invalid_strings_leave_destination_and_registers_unchanged() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"unchanged\0");
    memory.load(0x1f80_03fe, b"ab").unwrap();
    for ordinal in [20, 23, 28, 30] {
        args(&mut cpu, &[0x100, 0x9f80_03fe, 3]);
        let before = format!("{cpu:?}");
        assert!(invoke(ordinal, &mut cpu, &mut memory).is_err());
        assert_eq!(get(&memory, 0x100, 10), b"unchanged\0");
        assert_eq!(format!("{cpu:?}"), before);
    }
    memory.fill(0x1c00_0000, MAX_WORK_BYTES, b'x').unwrap();
    args(&mut cpu, &[0x8000_0000]);
    let before = format!("{cpu:?}");
    assert_eq!(
        invoke(27, &mut cpu, &mut memory),
        Err(ImportError::Unterminated {
            ordinal: 27,
            address: 0x8000_0000,
            limit: MAX_WORK_BYTES
        })
    );
    assert_eq!(format!("{cpu:?}"), before);
}

#[test]
fn destination_validation_for_string_writes_happens_before_commit() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"abc\0");
    memory.load(0x1f80_03fe, b"!!").unwrap();
    args(&mut cpu, &[0x1f80_03fe, 0x100]);
    let before = format!("{cpu:?}");
    assert!(invoke(23, &mut cpu, &mut memory).is_err());
    assert_eq!(memory.read(0x1f80_03fe, 2).unwrap(), b"!!");
    assert_eq!(format!("{cpu:?}"), before);
}

#[test]
fn large_counts_report_resource_limits_without_allocating_or_mutating_guest_data() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"unchanged");
    for ordinal in [10, 11, 12, 13, 14, 15, 16, 28, 29, 30] {
        args(&mut cpu, &[0x100, 0x200, MAX_WORK_BYTES as u32 + 1]);
        let before = format!("{cpu:?}");
        assert!(
            matches!(invoke(ordinal, &mut cpu, &mut memory), Err(ImportError::Limit { ordinal: number, .. }) if number == ordinal)
        );
        assert_eq!(get(&memory, 0x100, 9), b"unchanged");
        assert_eq!(format!("{cpu:?}"), before);
    }
}

#[test]
fn word_primitives_use_byte_count_whole_little_endian_words_and_preserve_the_tail() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"12345678");
    put(&mut memory, 0x200, b"........");
    args(&mut cpu, &[0xa000_0200, 0x8000_0100, 7]);
    invoke(40, &mut cpu, &mut memory).unwrap();
    assert_eq!(get(&memory, 0x200, 8), b"1234....");
    assert_eq!(cpu.r[2], 0xa000_0200);
    args(&mut cpu, &[0x200, 0x1234_5678, 7]);
    invoke(41, &mut cpu, &mut memory).unwrap();
    assert_eq!(
        get(&memory, 0x200, 8),
        [0x78, 0x56, 0x34, 0x12, b'.', b'.', b'.', b'.']
    );
    assert_eq!(cpu.r[2], 0x200);
    for ordinal in [40, 41] {
        args(&mut cpu, &[u32::MAX, u32::MAX, 3]);
        invoke(ordinal, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], u32::MAX);
    }
}

#[test]
fn word_primitives_validate_alignment_and_work_before_mutating_memory_or_v0() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0x100, b"unchanged");
    for (ordinal, values) in [
        (40, [0x100, 0x201, 4]),
        (40, [0x101, 0x200, 4]),
        (41, [0x101, 0, 4]),
        (40, [0x100, 0x200, MAX_WORK_BYTES as u32 + 4]),
        (41, [0x100, 0, MAX_WORK_BYTES as u32 + 4]),
    ] {
        args(&mut cpu, &values);
        let before = format!("{cpu:?}");
        assert!(invoke(ordinal, &mut cpu, &mut memory).is_err());
        assert_eq!(format!("{cpu:?}"), before);
        assert_eq!(get(&memory, 0x100, 9), b"unchanged");
    }
}

#[test]
fn strtol_uses_the_verified_ps2sdk_radix_sign_prefix_and_endptr_rules() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    for (text, base, value, end) in [
        ("123tail", 10, 123, 3),
        (" \t-42x", 10, (-42i32) as u32, 5),
        ("+17", 10, 17, 3),
        ("0779", 0, 63, 3),
        ("0x2aZ", 0, 42, 4),
        ("0XFF", 16, 255, 4),
        ("0b1012", 0, 5, 5),
        ("-0B11?", 2, (-3i32) as u32, 5),
        ("zZ!", 36, 1295, 2),
        ("  +no", 10, 0, 0),
        ("0x", 0, 0, 0),
        ("0b2", 2, 0, 0),
        ("0", 0, 0, 1),
        ("0012", 1, 0, 2),
    ] {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        put(&mut memory, 0x1000, &bytes);
        put(&mut memory, 0x2000, &[0xcc; 4]);
        args(&mut cpu, &[0xa020_1000, 0x8000_2000, base]);
        invoke(36, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], value, "{text:?}, base{base}");
        assert_eq!(
            u32::from_le_bytes(get(&memory, 0x2000, 4).try_into().unwrap()),
            0xa020_1000 + end
        );
    }
}

#[test]
fn strtol_clamps_32bit_overflow_but_still_consumes_all_valid_digits() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    for (text, value, end) in [
        ("2147483647!", 0x7fff_ffff, 10),
        ("2147483648!", 0x7fff_ffff, 10),
        ("-2147483648!", 0x8000_0000, 11),
        ("-2147483649!", 0x8000_0000, 11),
        ("9999999999999999999999999z", 0x7fff_ffff, 25),
    ] {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        put(&mut memory, 0x1000, &bytes);
        args(&mut cpu, &[0x1000, 0x2000, 10]);
        invoke(36, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], value, "{text}");
        assert_eq!(
            u32::from_le_bytes(get(&memory, 0x2000, 4).try_into().unwrap()),
            0x1000 + end
        );
    }
}

#[test]
fn strtol_validates_endptr_transactionally_and_null_endptr_does_not_write_ram_zero() {
    let mut memory = Memory::new();
    let mut cpu = cpu();
    put(&mut memory, 0, b"keep");
    put(&mut memory, 0x1000, b"123\0");
    args(&mut cpu, &[0x1000, 0, 10]);
    invoke(36, &mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.r[2], 123);
    assert_eq!(get(&memory, 0, 4), b"keep");
    for endptr in [0x2001, 0x1f80_03fe, 0x1f80_1078, u32::MAX] {
        args(&mut cpu, &[0x1000, endptr, 10]);
        let before = format!("{cpu:?}");
        assert!(invoke(36, &mut cpu, &mut memory).is_err());
        assert_eq!(format!("{cpu:?}"), before);
        assert_eq!(get(&memory, 0x1000, 4), b"123\0");
    }
    memory.load(0x1f80_03fe, b"12").unwrap();
    put(&mut memory, 0x2000, b"keep");
    args(&mut cpu, &[0x1f80_03fe, 0x2000, 10]);
    let before = format!("{cpu:?}");
    assert!(invoke(36, &mut cpu, &mut memory).is_err());
    assert_eq!(format!("{cpu:?}"), before);
    assert_eq!(get(&memory, 0x2000, 4), b"keep");
    for base in [37, u32::MAX] {
        args(&mut cpu, &[u32::MAX, 0x2000, base]);
        invoke(36, &mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2], 0);
        assert_eq!(get(&memory, 0x2000, 4), [0xff; 4]);
    }
}
