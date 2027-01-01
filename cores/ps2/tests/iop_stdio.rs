use ps2::{
    Memory,
    iop::Iop,
    iop_stdio::{Console, MAX_CAPACITY, MAX_FORMAT_BYTES, MAX_OUTPUT_BYTES, StdioError, sprintf},
};

const FORMAT: u32 = 0x1000;
const STACK: u32 = 0x8000;

fn put(memory: &mut Memory, offset: u32, bytes: &[u8]) {
    memory.load(0x1c00_0000 | offset, bytes).unwrap();
}
fn prepare(memory: &mut Memory, format: &[u8], words: &[u32]) -> Iop {
    let mut terminated = format.to_vec();
    terminated.push(0);
    put(memory, FORMAT, &terminated);
    let mut cpu = Iop::new(0x8000_1234);
    cpu.r[2] = 0xface_cafe;
    cpu.r[3] = 0x0123_4567;
    cpu.r[4] = 0xa000_0000 | FORMAT;
    cpu.r[29] = 0x8000_0000 | STACK;
    cpu.r[31] = 0x8000_5678;
    cpu.hi = 0x1111;
    cpu.lo = 0x2222;
    cpu.steps = 77;
    for (index, &word) in words.iter().enumerate() {
        let slot = index + 1;
        if slot < 4 {
            cpu.r[4 + slot] = word;
        } else {
            put(memory, STACK + (slot * 4) as u32, &word.to_le_bytes());
        }
    }
    cpu
}
fn expect(memory: &mut Memory, format: &[u8], words: &[u32], expected: &[u8]) {
    let mut cpu = prepare(memory, format, words);
    let mut expected_cpu = cpu.clone();
    expected_cpu.r[2] = expected.len() as u32;
    let mut console = Console::default();
    assert_eq!(
        console.printf(&mut cpu, memory).unwrap(),
        expected.len() as u32
    );
    assert_eq!(console.snapshot(), expected);
    assert_eq!(console.total_written(), expected.len() as u64);
    assert_eq!(console.capture_evicted(), 0);
    assert_eq!(format!("{cpu:?}"), format!("{expected_cpu:?}"));
}
fn reject(console: &mut Console, cpu: &mut Iop, memory: &Memory) -> StdioError {
    let before_cpu = format!("{cpu:?}");
    let before_console = format!("{console:?}");
    let error = console.printf(cpu, memory).unwrap_err();
    assert_eq!(format!("{cpu:?}"), before_cpu);
    assert_eq!(format!("{console:?}"), before_console);
    error
}

#[test]
fn actual_sio2man_formats_accept_iop_long_and_return_real_byte_counts() {
    // Read-only numerical/string observation from the game-owned SIO2MAN.IRX
    // v0x301 (6641 bytes): these two diagnostics use stdio printf ordinal 4.
    let mut memory = Memory::new();
    expect(
        &mut memory,
        b"SIO2_BASIC_THREAD : why I wakeup ? %08lx\n",
        &[0x89ab_cdef],
        b"SIO2_BASIC_THREAD : why I wakeup ? 89abcdef\n",
    );
    expect(
        &mut memory,
        b"SIO2MAN:invalid priority_main %d\n",
        &[(-42i32) as u32],
        b"SIO2MAN:invalid priority_main -42\n",
    );
}

#[test]
fn o32_walks_a1_through_a3_then_sp_plus_sixteen_without_reading_home_slots() {
    let mut memory = Memory::new();
    put(&mut memory, STACK, &[0xff; 16]);
    expect(
        &mut memory,
        b"%u,%u,%u,%u,%u,%u",
        &[11, 22, 33, 44, 55, 66],
        b"11,22,33,44,55,66",
    );
    // A register-only call does not require a readable stack home area.
    let mut cpu = prepare(&mut memory, b"%d %u %x", &[u32::MAX, 7, 0xfeed]);
    cpu.r[29] = 0xdead_0000;
    let mut console = Console::default();
    console.printf(&mut cpu, &memory).unwrap();
    assert_eq!(console.snapshot(), b"-1 7 feed");
}

#[test]
fn o32_64_bit_values_skip_odd_slots_and_use_little_endian_register_and_stack_pairs() {
    let mut memory = Memory::new();
    expect(
        &mut memory,
        b"%llx %u %llx %jd",
        &[
            0xdead_beef,
            0x89ab_cdef,
            0x0123_4567,
            7,
            0xbad0_bad0,
            0x7654_3210,
            0xfedc_ba98,
            0,
            0x8000_0000,
        ],
        b"123456789abcdef 7 fedcba9876543210 -9223372036854775808",
    );
    // A wide value must not straddle a3 and sp+16.
    expect(
        &mut memory,
        b"%u %u %llu",
        &[1, 2, 0xdead_beef, 0xffff_ffff, 0xffff_ffff],
        b"1 2 18446744073709551615",
    );
}

#[test]
fn integer_promotions_sign_prefix_precision_and_padding_have_concrete_results() {
    let mut memory = Memory::new();
    put(&mut memory, 0x3000, b"abcdef\0");
    expect(
        &mut memory,
        b"%+08d|%#08x|%#o|%.0u|%#.0o|%-6.3s|% d|%hhd|%hhu|%hd|%hu",
        &[
            (-12i32) as u32,
            0x2a,
            9,
            0,
            0,
            0x3000,
            7,
            0xff,
            0x1ff,
            0xffff,
            0x1ffff,
        ],
        b"-0000012|0x00002a|011||0|abc   | 7|-1|255|-1|65535",
    );
    expect(
        &mut memory,
        b"%08.3d|%#.4o|%#X|%+u|%zd|%tu",
        &[12, 7, 0xbeef, 5, 0x8000_0000, u32::MAX],
        b"     012|0007|0XBEEF|5|-2147483648|4294967295",
    );
}

#[test]
fn star_width_and_precision_consume_arguments_in_order_and_follow_signed_rules() {
    let mut memory = Memory::new();
    put(&mut memory, 0x3000, b"abcdef\0");
    expect(
        &mut memory,
        b"%*.*s|%0*d|%.*d",
        &[(-6i32) as u32, 3, 0x3000, 6, (-42i32) as u32, u32::MAX, 5],
        b"abc   |-00042|5",
    );
}

#[test]
fn strings_use_iop_aliases_and_real_mirror_boundaries_instead_of_ee_ram() {
    let mut memory = Memory::new();
    memory.load(0x3000, b"wrong EE\0").unwrap();
    put(&mut memory, 0x3000, b"IOP\0");
    put(&mut memory, 0x1f_fffe, b"xy");
    put(&mut memory, 0, b"z\0");
    expect(
        &mut memory,
        b"%s|%s",
        &[0xa040_3000, 0x803f_fffe],
        b"IOP|xyz",
    );
}

#[test]
fn bounded_string_precision_can_end_at_last_scratch_byte_and_zero_dereferences_nothing() {
    let mut memory = Memory::new();
    memory.load(0x1f80_03fd, b"abc").unwrap();
    expect(
        &mut memory,
        b"%.3s|%4.0s|%.0s",
        &[0xbf80_03fd, 0xffff_ffff, 0x1f80_1078],
        b"abc|    |",
    );
    let mut cpu = prepare(&mut memory, b"already staged %s", &[0xbf80_03fd]);
    let mut console = Console::default();
    assert!(matches!(
        reject(&mut console, &mut cpu, &memory),
        StdioError::InvalidMemory { .. }
    ));
}

#[test]
fn byte_output_retains_embedded_nul_non_utf8_lf_and_literal_percent() {
    let mut memory = Memory::new();
    put(&mut memory, 0x3000, &[0xff, 0x80, 0]);
    expect(
        &mut memory,
        b"%%:%c:%s\n",
        &[0x100, 0x3000],
        &[b'%', b':', 0, b':', 0xff, 0x80, b'\n'],
    );
    expect(
        &mut memory,
        b"%p %p",
        &[0, 0xa012_3456],
        b"0x00000000 0xa0123456",
    );
}

#[test]
fn capture_overrun_is_nonblocking_counted_and_drain_preserves_order() {
    let mut memory = Memory::new();
    let mut console = Console::new(5).unwrap();
    let mut cpu = prepare(&mut memory, b"abcd", &[]);
    assert_eq!(console.printf(&mut cpu, &memory).unwrap(), 4);
    assert_eq!(console.snapshot(), b"abcd");
    let mut cpu = prepare(&mut memory, b"efgh", &[]);
    assert_eq!(console.printf(&mut cpu, &memory).unwrap(), 4);
    assert_eq!(cpu.r[2], 4);
    assert_eq!(console.snapshot(), b"defgh");
    assert_eq!(console.capture_evicted(), 3);
    assert_eq!(console.drain_up_to(2), b"de");
    let mut cpu = prepare(&mut memory, b"1234567", &[]);
    assert_eq!(console.printf(&mut cpu, &memory).unwrap(), 7);
    assert_eq!(console.snapshot(), b"34567");
    assert_eq!(console.capture_evicted(), 8);
    assert_eq!(console.total_written(), 15);
    assert_eq!(console.drain(), b"34567");
    assert!(console.is_empty());
    assert_eq!(console.total_written(), 15);
    assert_eq!(console.capture_evicted(), 8);
}

#[test]
fn disabled_capture_still_accepts_and_counts_real_formatted_output() {
    let mut memory = Memory::new();
    let mut cpu = prepare(&mut memory, b"hello %d", &[123]);
    let mut console = Console::new(0).unwrap();
    assert_eq!(console.printf(&mut cpu, &memory).unwrap(), 9);
    assert_eq!(cpu.r[2], 9);
    assert!(console.is_empty());
    assert_eq!(console.total_written(), 9);
    assert_eq!(console.capture_evicted(), 9);
    assert_eq!(
        Console::new(MAX_CAPACITY + 1).unwrap_err(),
        StdioError::InvalidCapacity {
            requested: MAX_CAPACITY + 1,
            limit: MAX_CAPACITY
        }
    );
}

#[test]
fn unsupported_or_malformed_late_conversion_commits_no_partial_bytes_or_registers() {
    let mut memory = Memory::new();
    let mut console = Console::new(5).unwrap();
    let mut cpu = prepare(&mut memory, b"prior", &[]);
    console.printf(&mut cpu, &memory).unwrap();
    for format in [
        b"prefix %u %f".as_slice(),
        b"prefix %e",
        b"prefix %n",
        b"prefix %ls",
        b"prefix %lc",
        b"prefix %q",
        b"prefix %1$d",
    ] {
        let mut cpu = prepare(&mut memory, format, &[9]);
        assert!(matches!(
            reject(&mut console, &mut cpu, &memory),
            StdioError::Unsupported { .. }
        ));
    }
    for format in [b"prefix %".as_slice(), b"prefix %.3", b"prefix %ll"] {
        let mut cpu = prepare(&mut memory, format, &[]);
        assert!(matches!(
            reject(&mut console, &mut cpu, &memory),
            StdioError::InvalidFormat { .. }
        ));
    }
}

#[test]
fn mmio_rom_ee_window_and_overflowing_stack_pointers_are_preflight_errors() {
    let mut memory = Memory::new();
    memory.iop_hardware.interrupt_control = 1;
    let mut console = Console::default();
    for pointer in [0x0080_0000, 0x1c00_3000, 0x1f80_1078, 0xbfc0_0000, u32::MAX] {
        let mut cpu = prepare(&mut memory, b"prefix %s", &[pointer]);
        assert!(matches!(
            reject(&mut console, &mut cpu, &memory),
            StdioError::InvalidMemory { .. }
        ));
    }
    assert_eq!(
        memory.iop_hardware.interrupt_control, 1,
        "read-disable MMIO never touched"
    );
    let mut cpu = prepare(&mut memory, b"%u %u %u %u", &[1, 2, 3, 4]);
    cpu.r[29] = 0xffff_fff8;
    assert!(matches!(
        reject(&mut console, &mut cpu, &memory),
        StdioError::InvalidMemory { .. }
    ));
    let mut cpu = prepare(&mut memory, b"%u %u %u %u", &[1, 2, 3, 4]);
    cpu.r[29] = STACK + 1;
    assert!(matches!(
        reject(&mut console, &mut cpu, &memory),
        StdioError::MisalignedStack { alignment: 4, .. }
    ));
    let mut cpu = prepare(&mut memory, b"%u %u %llu", &[1, 2, 0, 3, 4]);
    cpu.r[29] = STACK + 4;
    assert!(matches!(
        reject(&mut console, &mut cpu, &memory),
        StdioError::MisalignedStack { alignment: 8, .. }
    ));
}

#[test]
fn independent_work_bounds_reject_huge_fields_and_unterminated_format_transactionally() {
    let mut memory = Memory::new();
    let mut console = Console::new(1).unwrap();
    for (format, words) in [
        (b"prefix %65537u".as_slice(), vec![1]),
        (b"prefix %*d".as_slice(), vec![0x8000_0000, 1]),
        (b"prefix %.*s".as_slice(), vec![65537, 0x3000]),
        (b"%65536u!".as_slice(), vec![1]),
        (b"%999999999999999999999999999999u".as_slice(), vec![1]),
    ] {
        let mut cpu = prepare(&mut memory, format, &words);
        assert!(matches!(
            reject(&mut console, &mut cpu, &memory),
            StdioError::Limit { .. }
        ));
    }
    let mut cpu = prepare(&mut memory, b"", &[]);
    put(&mut memory, FORMAT, &vec![b'a'; MAX_FORMAT_BYTES]);
    assert_eq!(
        reject(&mut console, &mut cpu, &memory),
        StdioError::Unterminated {
            address: 0xa000_0000 | FORMAT,
            limit: MAX_FORMAT_BYTES
        }
    );
    // The work limit is inclusive and independent of a one-byte capture.
    let mut cpu = prepare(&mut memory, b"%65536u", &[1]);
    assert_eq!(
        console.printf(&mut cpu, &memory).unwrap(),
        MAX_OUTPUT_BYTES as u32
    );
    assert_eq!(cpu.r[2], MAX_OUTPUT_BYTES as u32);
    assert_eq!(console.snapshot(), b"1");
    assert_eq!(console.capture_evicted(), (MAX_OUTPUT_BYTES - 1) as u64);
}

const BUFFER: u32 = 0x3000;
const TEXT: u32 = 0x2000;

/// sprintf(buffer, format, ...): the format moves to a1 and its arguments
/// start at a2, the third o32 slot.
fn prepare_sprintf(memory: &mut Memory, format: &[u8], words: &[u32]) -> Iop {
    let mut cpu = prepare(memory, format, &[]);
    cpu.r[5] = cpu.r[4];
    cpu.r[4] = 0x8000_0000 | BUFFER;
    for (index, &word) in words.iter().enumerate() {
        let slot = index + 2;
        if slot < 4 {
            cpu.r[4 + slot] = word;
        } else {
            put(memory, STACK + (slot * 4) as u32, &word.to_le_bytes());
        }
    }
    cpu
}

#[test]
fn sprintf_writes_the_bytes_and_a_nul_and_counts_without_it() {
    let mut memory = Memory::new();
    put(&mut memory, TEXT, b"ADX\0");
    put(&mut memory, BUFFER, &[0xee; 32]);
    let format = b"%s v%d.%02d %x";
    let mut cpu = prepare_sprintf(&mut memory, format, &[0x8000_0000 | TEXT, 1, 5, 0xbeef]);
    let expected = b"ADX v1.05 beef";
    assert_eq!(
        sprintf(&mut cpu, &mut memory).unwrap(),
        expected.len() as u32
    );
    assert_eq!(cpu.r[2], expected.len() as u32);
    let written = memory.read(0x1c00_0000 | BUFFER, 32).unwrap();
    assert_eq!(&written[..expected.len()], expected);
    assert_eq!(written[expected.len()], 0);
    assert_eq!(written[expected.len() + 1], 0xee, "nothing past the NUL");
}

#[test]
fn sprintf_that_fails_writes_nothing() {
    let mut memory = Memory::new();
    put(&mut memory, BUFFER, &[0xee; 8]);
    let mut cpu = prepare_sprintf(&mut memory, b"%f", &[0]);
    assert!(sprintf(&mut cpu, &mut memory).is_err());
    assert_eq!(memory.read(0x1c00_0000 | BUFFER, 8).unwrap(), [0xee; 8]);
    assert_eq!(cpu.r[2], 0xface_cafe);
}
