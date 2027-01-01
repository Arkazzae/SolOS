use psp::{Memory, elf};

const BASE: u32 = 0x0880_4000;

fn word(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn half(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn prx() -> Vec<u8> {
    let mut bytes = vec![0; 0x260];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xffa0);
    half(&mut bytes, 18, 8);
    word(&mut bytes, 20, 1);
    word(&mut bytes, 24, 0x100);
    word(&mut bytes, 28, 52);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 3);
    // Executable segment: relative address 0x100, file offset 0x100.
    for (offset, value) in [
        (52, 1),
        (56, 0x100),
        (60, 0x100),
        (68, 0x80),
        (72, 0x80),
        (76, 5),
        (80, 4),
    ] {
        word(&mut bytes, offset, value);
    }
    // Data segment: relative address 0x1000, with a BSS tail.
    for (offset, value) in [
        (84, 1),
        (88, 0x200),
        (92, 0x1000),
        (100, 0x20),
        (104, 0x40),
        (108, 6),
        (112, 4),
    ] {
        word(&mut bytes, offset, value);
    }
    // PSP packed relocation program header.
    word(&mut bytes, 116, 0x7000_00a0);
    word(&mut bytes, 120, 0x240);
    word(&mut bytes, 132, 32);
    word(&mut bytes, 0x100, 0x3c01_0000); // lui r1, high16(target).
    word(&mut bytes, 0x104, 0x2421_7ffc); // addiu r1, r1, low16(target).
    word(&mut bytes, 0x108, 0x0c00_0008); // jal segment0+0x20.
    word(&mut bytes, 0x10c, 0x24); // Full address relative to segment1.
    for (index, (offset, info)) in [(0, 5), (4, 6), (8, 4), (12, 0x0001_0002)]
        .into_iter()
        .enumerate()
    {
        word(&mut bytes, 0x240 + index * 8, offset);
        word(&mut bytes, 0x244 + index * 8, info);
    }
    bytes
}

#[test]
fn relocates_hi_lo_jumps_and_cross_segment_addresses() {
    let bytes = prx();
    let original = bytes.clone();
    let mut memory = Memory::new();
    let executable = elf::load(&mut memory, &bytes).unwrap();
    assert_eq!(bytes, original);
    assert_eq!(executable.entry, BASE + 0x100);
    assert_eq!(executable.segments.len(), 2);
    assert_eq!(executable.segments[1].address, BASE + 0x1000);
    assert_eq!(executable.segments[1].size, 0x40);
    assert_eq!(memory.read_u32(BASE + 0x100).unwrap(), 0x3c01_0881);
    assert_eq!(memory.read_u32(BASE + 0x104).unwrap(), 0x2421_c0fc);
    assert_eq!(memory.read_u32(BASE + 0x108).unwrap(), 0x0e20_1048);
    assert_eq!(memory.read_u32(BASE + 0x10c).unwrap(), BASE + 0x1024);
    assert_eq!(memory.read_u32(BASE + 0x1020).unwrap(), 0);
}

#[test]
fn relocates_at_a_host_selected_base() {
    let mut memory = Memory::new();
    let base = 0x0900_0000;
    let executable = elf::load_at(&mut memory, &prx(), base).unwrap();
    assert_eq!(executable.entry, base + 0x100);
    assert_eq!(memory.read_u32(base + 0x10c).unwrap(), base + 0x1024);
}

#[test]
fn rejects_bad_relocations_before_touching_guest_memory() {
    let mut memory = Memory::new();
    memory.write_u32(BASE + 0x100, 0xfeed_beef).unwrap();
    for (offset, value) in [
        (132, 31),            // Table contains a partial final record.
        (0x240, 0x80),        // Patch points beyond file-backed code.
        (0x244, 0x0000_ff02), // Target segment does not exist.
        (0x244, 0x00ff_0002), // Referenced segment does not exist.
        (0x244, 0x0000_0202), // Target is a relocation segment, not PT_LOAD.
        (0x244, 3),           // Unsupported relocation type.
        (0x24c, 2),           // HI16 no longer has a LO16 pair.
        (116, 0x7000_00a1),   // Standard records are not a valid compressed stream.
    ] {
        let mut bytes = prx();
        word(&mut bytes, offset, value);
        assert!(elf::load(&mut memory, &bytes).is_err(), "field {offset:#x}");
        assert_eq!(memory.read_u32(BASE + 0x100).unwrap(), 0xfeed_beef);
    }
    assert!(elf::load_at(&mut memory, &prx(), 0xffff_fffc).is_err());
}

#[test]
fn accepts_multiple_hi16_records_sharing_a_lo16() {
    let mut bytes = prx();
    bytes.resize(0x268, 0);
    word(&mut bytes, 132, 40);
    word(&mut bytes, 0x110, 0x3c02_0000);
    // The extra HI16 precedes the original LO16 in relocation order.
    let rest = bytes[0x248..0x260].to_vec();
    bytes[0x250..0x268].copy_from_slice(&rest);
    word(&mut bytes, 0x248, 0x10);
    word(&mut bytes, 0x24c, 5);
    let mut memory = Memory::new();
    elf::load(&mut memory, &bytes).unwrap();
    assert_eq!(memory.read_u32(BASE + 0x110).unwrap(), 0x3c02_0881);
}

#[test]
fn rejects_overlapping_relocation_tables() {
    let mut bytes = prx();
    half(&mut bytes, 44, 4);
    let header = bytes[116..148].to_vec();
    bytes[148..180].copy_from_slice(&header);
    let mut memory = Memory::new();
    assert!(elf::load(&mut memory, &bytes).is_err());
}

fn compressed_prx(stream: &[u8]) -> Vec<u8> {
    let mut bytes = prx();
    bytes.resize(0x240 + stream.len(), 0);
    word(&mut bytes, 116, 0x7000_00a1);
    word(&mut bytes, 132, stream.len() as u32);
    bytes[0x240..].copy_from_slice(stream);
    bytes
}

#[test]
fn decodes_compressed_cross_segment_relocation() {
    // Two-bit flag/type indexes, one segment bit. Flag 1 selects patch
    // segment 0/base offset 0; flag 2 patches a word 12 bytes later.
    let stream = [0, 0, 2, 2, 3, 0, 1, 2, 2, 1, 0, 0x8e, 0x01];
    let mut memory = Memory::new();
    elf::load(&mut memory, &compressed_prx(&stream)).unwrap();
    assert_eq!(memory.read_u32(BASE + 0x10c).unwrap(), BASE + 0x1024);
}

#[test]
fn compressed_hi16_reuses_signed_low_addend_and_handles_negative_delta() {
    let mut stream = vec![0, 0, 3, 2, 5, 0, 0x11, 0x09, 1, 3, 4, 5];
    for command in [1u16, 18, 0x7ffc, 1043, 0xfd24] {
        stream.extend_from_slice(&command.to_le_bytes());
    }
    let mut bytes = compressed_prx(&stream);
    word(&mut bytes, 0x110, 0x3c02_0000);
    let mut memory = Memory::new();
    elf::load(&mut memory, &bytes).unwrap();
    assert_eq!(memory.read_u32(BASE + 0x100).unwrap(), 0x3c01_0881);
    assert_eq!(memory.read_u32(BASE + 0x110).unwrap(), 0x3c02_0881);
    assert_eq!(memory.read_u32(BASE + 0x104).unwrap(), 0x2421_c0fc);
}

#[test]
fn rejects_truncated_and_invalid_compressed_commands_transactionally() {
    let stream = [0, 0, 2, 2, 3, 0, 1, 2, 2, 1, 0, 0x8e, 0x01];
    let mut memory = Memory::new();
    memory.write_u32(BASE + 0x10c, 0xfeed_beef).unwrap();
    for length in 0..stream.len() {
        let bytes = compressed_prx(&stream[..length]);
        // An empty command suffix is valid: it requests no relocations.
        if length == 9 || length == 11 {
            continue;
        }
        assert!(elf::load(&mut memory, &bytes).is_err(), "length {length}");
        assert_eq!(memory.read_u32(BASE + 0x10c).unwrap(), 0xfeed_beef);
    }
    for (offset, value) in [(2, 16), (4, 0), (11, 0x8f), (11, 0x9e)] {
        let mut bad = stream;
        bad[offset] = value;
        assert!(
            elf::load(&mut memory, &compressed_prx(&bad)).is_err(),
            "stream field {offset}"
        );
        assert_eq!(memory.read_u32(BASE + 0x10c).unwrap(), 0xfeed_beef);
    }
}

#[test]
fn sentinel_entry_requires_actual_library_metadata_and_exports() {
    let mut memory = Memory::new();
    memory.write_u32(BASE + 0x100, 0xfeed_beef).unwrap();
    for sentinel in [0, u32::MAX] {
        let mut bytes = prx();
        word(&mut bytes, 24, sentinel);
        assert!(elf::load(&mut memory, &bytes).is_err());
        assert_eq!(memory.read_u32(BASE + 0x100).unwrap(), 0xfeed_beef);
    }
}
