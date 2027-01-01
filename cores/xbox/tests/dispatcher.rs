use xbox::dispatcher::{self, DispatcherError};
use xbox::memory::Memory;

fn filled() -> Memory {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 4096).unwrap();
    memory.write_bytes(0x1000, &[0xa5; 4096]).unwrap();
    memory
}

#[test]
fn dpc_stores_guest_callback_without_touching_uninitialized_fields() {
    let mut memory = filled();
    dispatcher::initialize_dpc(&mut memory, 0x1010, 0x12345678, 0xabcdef01).unwrap();
    assert_eq!(memory.read16(0x1010), Ok(0x13));
    assert_eq!(memory.read8(0x1012), Ok(0));
    assert_eq!(memory.read8(0x1013), Ok(0xa5));
    assert_eq!(memory.read32(0x1014), Ok(0xa5a5a5a5));
    assert_eq!(memory.read32(0x1018), Ok(0xa5a5a5a5));
    assert_eq!(memory.read32(0x101c), Ok(0x12345678));
    assert_eq!(memory.read32(0x1020), Ok(0xabcdef01));
    assert_eq!(memory.read32(0x1024), Ok(0xa5a5a5a5));
    assert_eq!(memory.read32(0x1028), Ok(0xa5a5a5a5));
    assert_eq!(memory.read8(0x100f), Ok(0xa5));
    assert_eq!(memory.read8(0x102c), Ok(0xa5));
}

#[test]
fn both_timer_types_start_unsignaled_with_an_empty_guest_wait_list() {
    for kind in 0..=1 {
        let mut memory = filled();
        dispatcher::initialize_timer(&mut memory, 0x1010, kind).unwrap();
        assert_eq!(memory.read8(0x1010), Ok(8 + kind as u8));
        assert_eq!(memory.read8(0x1011), Ok(0xa5)); // Absolute set when armed.
        assert_eq!(memory.read8(0x1012), Ok(10));
        assert_eq!(memory.read8(0x1013), Ok(0));
        assert_eq!(memory.read32(0x1014), Ok(0));
        assert_eq!(memory.read32(0x1018), Ok(0x1018));
        assert_eq!(memory.read32(0x101c), Ok(0x1018));
        for at in (0x1020..0x1030).step_by(4) {
            assert_eq!(memory.read32(at), Ok(0));
        }
        assert_eq!(memory.read32(0x1030), Ok(0xa5a5a5a5)); // Dpc unchanged.
        assert_eq!(memory.read32(0x1034), Ok(0));
        assert_eq!(memory.read8(0x1038), Ok(0xa5));
    }
}

#[test]
fn initialization_obeys_virtual_to_physical_mapping_and_pointer_view() {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(0x5000, 4096).unwrap();
    let physical = memory.physical_address(0x5000).unwrap();
    dispatcher::initialize_timer(&mut memory, 0x80000000 + physical, 1).unwrap();
    assert_eq!(memory.read8(0x5000), Ok(9));
    assert_eq!(memory.read32(0x5008), Ok(0x80000000 + physical + 8));
}

#[test]
fn invalid_type_null_and_partial_object_leave_existing_memory_intact() {
    let mut memory = filled();
    assert!(matches!(
        dispatcher::initialize_timer(&mut memory, 0x1010, 2),
        Err(DispatcherError::Invalid(_))
    ));
    assert!(matches!(
        dispatcher::initialize_dpc(&mut memory, 0, 1, 2),
        Err(DispatcherError::Invalid(_))
    ));
    assert!(dispatcher::initialize_timer(&mut memory, 0x1ff0, 0).is_err());
    assert!(dispatcher::initialize_dpc(&mut memory, 0x1ff0, 1, 2).is_err());
    let mut bytes = [0; 4096];
    memory.read_bytes(0x1000, &mut bytes).unwrap();
    assert_eq!(bytes, [0xa5; 4096]);
}
