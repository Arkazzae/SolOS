use xbox::memory::{Memory, UserProtection};
use xbox::object::{self, ObjectError};

fn memory() -> Memory {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(0x10000, 4096).unwrap();
    memory
}

fn string(memory: &mut Memory, at: u32, length: u16, maximum: u16, buffer: u32) {
    memory.write16(at, length).unwrap();
    memory.write16(at + 2, maximum).unwrap();
    memory.write32(at + 4, buffer).unwrap();
}

#[test]
fn counted_bytes_need_no_terminator_or_maximum_length_backing() {
    let mut memory = memory();
    string(&mut memory, 0x10000, 3, u16::MAX, 0x10ffd);
    memory.write_bytes(0x10ffd, &[0xff, 0, 0x80]).unwrap();
    let name = object::read_name(&memory, 0x10000).unwrap();
    assert_eq!(name.bytes, [0xff, 0, 0x80]);
    assert_eq!(name.maximum_length, u16::MAX);
}

#[test]
fn attributes_use_twelve_byte_xbox_layout_and_preserve_namespace_flags() {
    let mut memory = memory();
    let path = b"\\Device\\Harddisk0\\partition1\\";
    string(
        &mut memory,
        0x10000,
        path.len() as u16,
        path.len() as u16,
        0x10100,
    );
    memory.write_bytes(0x10100, path).unwrap();
    memory
        .write32(0x10ff4, object::DOS_DEVICES_DIRECTORY)
        .unwrap();
    memory.write32(0x10ff8, 0x10000).unwrap();
    memory
        .write32(0x10ffc, object::OBJ_CASE_INSENSITIVE)
        .unwrap();
    let attributes = object::read_attributes(&memory, 0x10ff4).unwrap();
    assert_eq!(attributes.root_directory, object::DOS_DEVICES_DIRECTORY);
    assert_eq!(attributes.attributes, object::OBJ_CASE_INSENSITIVE);
    assert_eq!(attributes.name.unwrap().bytes, path);
}

#[test]
fn absent_name_and_empty_counted_name_remain_distinct() {
    let mut memory = memory();
    let empty = object::read_attributes(&memory, 0x10000).unwrap();
    assert_eq!(empty.name, None);
    let counted = object::read_name(&memory, 0x10000).unwrap();
    assert!(counted.bytes.is_empty());
    memory.write32(0x10104, 0x10000).unwrap();
    assert!(
        object::read_attributes(&memory, 0x10100)
            .unwrap()
            .name
            .is_some()
    );
}

#[test]
fn malformed_lengths_and_null_nonempty_buffers_are_rejected() {
    let mut memory = memory();
    string(&mut memory, 0x10000, 2, 1, 0x10100);
    assert!(matches!(
        object::read_name(&memory, 0x10000),
        Err(ObjectError::Invalid(_))
    ));
    string(&mut memory, 0x10000, 1, 1, 0);
    assert!(matches!(
        object::read_name(&memory, 0x10000),
        Err(ObjectError::Invalid(_))
    ));
    string(&mut memory, 0x10000, 4097, 4097, 0x10100);
    assert_eq!(
        object::read_name(&memory, 0x10000),
        Err(ObjectError::NameTooLong)
    );
    assert!(object::read_name(&memory, 0).is_err());
    assert!(object::read_attributes(&memory, 0).is_err());
}

#[test]
fn invalid_header_and_buffer_ranges_fail_without_host_allocation_from_maximum() {
    let mut memory = memory();
    assert!(object::read_attributes(&memory, u32::MAX - 3).is_err());
    string(&mut memory, 0x10000, 4, u16::MAX, 0x10ffe);
    assert!(matches!(
        object::read_name(&memory, 0x10000),
        Err(ObjectError::Memory(_))
    ));
}

#[test]
fn readonly_names_can_be_read_while_noaccess_names_fault() {
    let mut memory = memory();
    string(&mut memory, 0x10000, 2, 2, 0x10100);
    memory.write_bytes(0x10100, b"D:").unwrap();
    memory
        .protect_user_pages(0x10000, 4096, UserProtection::ReadOnly)
        .unwrap();
    assert_eq!(object::read_name(&memory, 0x10000).unwrap().bytes, b"D:");
    memory
        .protect_user_pages(0x10000, 4096, UserProtection::NoAccess)
        .unwrap();
    assert!(matches!(
        object::read_name(&memory, 0x10000),
        Err(ObjectError::Memory(_))
    ));
}

#[test]
fn ansi_initialization_aliases_source_and_distinguishes_null_from_empty() {
    let mut memory = memory();
    memory.write_bytes(0x10100, b"T:\\5443000d\0").unwrap();
    object::initialize_ansi_string(&mut memory, 0x10000, 0x10100).unwrap();
    let name = object::read_name(&memory, 0x10000).unwrap();
    assert_eq!(name.length, 11);
    assert_eq!(name.maximum_length, 12);
    assert_eq!(name.buffer, 0x10100);
    memory.write8(0x10100, b'U').unwrap();
    assert_eq!(
        object::read_name(&memory, 0x10000).unwrap().bytes,
        b"U:\\5443000d"
    );
    object::initialize_ansi_string(&mut memory, 0x10000, 0).unwrap();
    assert_eq!(memory.read32(0x10000), Ok(0));
    assert_eq!(memory.read32(0x10004), Ok(0));
    object::initialize_ansi_string(&mut memory, 0x10000, 0x1010b).unwrap();
    assert_eq!(memory.read16(0x10000), Ok(0));
    assert_eq!(memory.read16(0x10002), Ok(1));
    assert_eq!(memory.read32(0x10004), Ok(0x1010b));
}

#[test]
fn invalid_or_unterminated_ansi_source_and_readonly_destination_publish_nothing() {
    let mut memory = memory();
    memory.write_bytes(0x10000, &[0xa5; 8]).unwrap();
    memory.write_bytes(0x10ffe, b"AB").unwrap();
    assert!(object::initialize_ansi_string(&mut memory, 0x10000, 0x10ffe).is_err());
    assert_eq!(memory.read32(0x10000), Ok(0xa5a5a5a5));
    assert_eq!(memory.read32(0x10004), Ok(0xa5a5a5a5));
    memory
        .protect_user_pages(0x10000, 4096, UserProtection::ReadOnly)
        .unwrap();
    assert!(object::initialize_ansi_string(&mut memory, 0x10000, 0).is_err());
    assert_eq!(memory.read32(0x10000), Ok(0xa5a5a5a5));
}

#[test]
fn ansi_initialization_checks_the_ushort_boundary_without_allocating_a_string_copy() {
    let mut memory = memory();
    memory.map_virtual_zeroed(0x20000, 65536).unwrap();
    memory.write_bytes(0x20000, &[b'A'; 65534]).unwrap();
    object::initialize_ansi_string(&mut memory, 0x10000, 0x20000).unwrap();
    assert_eq!(memory.read16(0x10000), Ok(65534));
    assert_eq!(memory.read16(0x10002), Ok(65535));
    memory.write8(0x2fffe, b'A').unwrap();
    assert_eq!(
        object::initialize_ansi_string(&mut memory, 0x10000, 0x20000),
        Err(ObjectError::NameTooLong)
    );
    assert_eq!(memory.read16(0x10000), Ok(65534));
    assert_eq!(memory.read16(0x10002), Ok(65535));
}

#[test]
fn counted_equality_ignores_maximum_length_and_preserves_embedded_nul() {
    let mut memory = memory();
    string(&mut memory, 0x10000, 3, 0, 0x10100);
    string(&mut memory, 0x10008, 3, 1, 0x10200);
    memory.write_bytes(0x10100, b"A\0b").unwrap();
    memory.write_bytes(0x10200, b"a\0B").unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, false),
        Ok(false)
    );
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, true),
        Ok(true)
    );
    memory.write8(0x10202, b'C').unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, true),
        Ok(false)
    );
}

#[test]
fn equality_short_circuits_lengths_empty_strings_and_first_mismatch() {
    let mut memory = memory();
    memory.write16(0x10ffe, 2).unwrap(); // Rest of this header is unmapped.
    memory.write16(0x10000, 3).unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10ffe, 0x10000, true),
        Ok(false)
    );
    memory.write16(0x10ffe, 0).unwrap();
    memory.write16(0x10000, 0).unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10ffe, 0x10000, true),
        Ok(true)
    );
    string(&mut memory, 0x10000, 2, 2, 0x10fff);
    string(&mut memory, 0x10008, 2, 2, 0x10100);
    memory.write8(0x10fff, b'X').unwrap();
    memory.write_bytes(0x10100, b"YZ").unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, false),
        Ok(false)
    );
    memory.write8(0x10100, b'X').unwrap();
    assert!(object::equal_strings(&memory, 0x10000, 0x10008, false).is_err());
}

#[test]
fn equality_uses_fixed_xbox_byte_uppercase_and_not_host_locale() {
    let mut memory = memory();
    string(&mut memory, 0x10000, 8, 8, 0x10100);
    string(&mut memory, 0x10008, 8, 8, 0x10200);
    memory
        .write_bytes(0x10100, &[b'z', 0xe0, 0xf6, 0xf7, 0xf8, 0xfe, 0xff, 0x9a])
        .unwrap();
    memory
        .write_bytes(0x10200, &[b'Z', 0xc0, 0xd6, 0xf7, 0xd8, 0xde, b'?', 0x9a])
        .unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, true),
        Ok(true)
    );
    memory.write8(0x10207, 0x8a).unwrap(); // CP1252-style folding is not this profile.
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, true),
        Ok(false)
    );
}

#[test]
fn counted_equality_has_no_filesystem_path_length_limit_or_guest_writes() {
    let mut memory = memory();
    memory.map_virtual_zeroed(0x20000, 16384).unwrap();
    string(&mut memory, 0x10000, 5000, 0, 0x20000);
    string(&mut memory, 0x10008, 5000, 0, 0x22000);
    memory.write_bytes(0x20000, &[b'A'; 5000]).unwrap();
    memory.write_bytes(0x22000, &[b'a'; 5000]).unwrap();
    memory
        .protect_user_pages(0x20000, 16384, UserProtection::ReadOnly)
        .unwrap();
    assert_eq!(
        object::equal_strings(&memory, 0x10000, 0x10008, true),
        Ok(true)
    );
    assert!(object::equal_strings(&memory, 0, 0x10008, true).is_err());
}
