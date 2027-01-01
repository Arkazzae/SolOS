use xbox::cpu::{Cpu, EAX, ESP, StepOutcome};
use xbox::memory::Memory;
use xbox::notifications::{NotificationError, ShutdownNotifications};

const HEAD: u32 = 0x8100_0000;
const OBJECTS: u32 = 0x20000;
const CODE: u32 = 0x10000;
const MARKER: u32 = OBJECTS + 0x800;

fn setup() -> (ShutdownNotifications, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(HEAD, 4096).unwrap();
    memory.map_virtual_zeroed(OBJECTS, 4096).unwrap();
    memory.map_virtual_zeroed(CODE, 4096).unwrap();
    // void NTAPI notification(registration): record the supplied guest pointer.
    let mut code = vec![0x8b, 0x44, 0x24, 0x04, 0xa3];
    code.extend(MARKER.to_le_bytes());
    code.extend([0xc2, 4, 0]);
    memory.write_bytes(CODE, &code).unwrap();
    let notifications = ShutdownNotifications::new(&mut memory, HEAD).unwrap();
    (notifications, memory)
}

fn object(memory: &mut Memory, index: u32, priority: i32) -> u32 {
    let address = OBJECTS + index * 32;
    memory.write32(address, CODE).unwrap();
    memory.write32(address + 4, priority as u32).unwrap();
    address
}

#[test]
fn descending_signed_priorities_and_equal_priority_fifo_are_intrusive_guest_state() {
    let (mut notifications, mut memory) = setup();
    let priorities = [0, -1, i32::MAX, i32::MIN, 5, 5, 0];
    let mut objects = Vec::new();
    for (index, priority) in priorities.into_iter().enumerate() {
        let address = object(&mut memory, index as u32, priority);
        objects.push(address);
        notifications
            .set_registered(&mut memory, address, true)
            .unwrap();
    }
    let expected = [
        objects[2], objects[4], objects[5], objects[0], objects[6], objects[1], objects[3],
    ];
    assert_eq!(notifications.len(), 7);
    assert_eq!(
        notifications
            .pending(&memory)
            .unwrap()
            .iter()
            .map(|entry| entry.registration)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(memory.read32(HEAD).unwrap(), expected[0] + 8);
    assert_eq!(memory.read32(HEAD + 4).unwrap(), expected[6] + 8);
    for (index, address) in expected.into_iter().enumerate() {
        assert_eq!(memory.read32(address).unwrap(), CODE);
        assert_eq!(
            memory.read32(address + 8).unwrap(),
            expected.get(index + 1).map_or(HEAD, |next| next + 8)
        );
        assert_eq!(
            memory.read32(address + 12).unwrap(),
            if index == 0 {
                HEAD
            } else {
                expected[index - 1] + 8
            }
        );
    }
    assert_eq!(memory.read32(MARKER).unwrap(), 0); // Register never called code.
}

#[test]
fn dequeue_does_not_fake_delivery_and_guest_callback_receives_registration_pointer() {
    let (mut notifications, mut memory) = setup();
    let address = object(&mut memory, 0, 5);
    notifications
        .set_registered(&mut memory, address, true)
        .unwrap();
    assert_eq!(memory.read32(MARKER).unwrap(), 0);
    let callback = notifications
        .take_next_for_shutdown(&mut memory)
        .unwrap()
        .unwrap();
    assert_eq!(
        (callback.registration, callback.routine, callback.priority),
        (address, CODE, 5)
    );
    assert!(notifications.is_empty());
    assert_eq!(memory.read32(HEAD).unwrap(), HEAD);
    assert_eq!(memory.read32(HEAD + 4).unwrap(), HEAD);
    assert_eq!(memory.read32(MARKER).unwrap(), 0); // Dequeue is not execution.
    let sp = OBJECTS + 0xf00;
    memory.write32(sp, 0xf000_1234).unwrap();
    memory.write32(sp + 4, callback.registration).unwrap();
    let mut cpu = Cpu::new(callback.routine, sp);
    for _ in 0..3 {
        assert_eq!(cpu.step(&mut memory).unwrap(), StepOutcome::Continue);
    }
    assert_eq!(memory.read32(MARKER).unwrap(), address);
    assert_eq!(cpu.regs[EAX], address);
    assert_eq!(cpu.regs[ESP], sp + 8); // Real NTAPI ret4.
    assert_eq!(cpu.eip, 0xf000_1234);
    assert_eq!(
        notifications.take_next_for_shutdown(&mut memory).unwrap(),
        None
    );
}

#[test]
fn physical_alias_duplicates_are_rejected_and_unregistration_removes_the_same_node() {
    let (mut notifications, mut memory) = setup();
    let first = object(&mut memory, 0, 1);
    let second = object(&mut memory, 1, 0);
    notifications
        .set_registered(&mut memory, first, true)
        .unwrap();
    notifications
        .set_registered(&mut memory, second, true)
        .unwrap();
    let alias = 0x8000_0000 | memory.physical_address(first).unwrap();
    assert_eq!(
        notifications.set_registered(&mut memory, alias, true),
        Err(NotificationError::AlreadyRegistered(alias))
    );
    assert_eq!(notifications.len(), 2);
    notifications
        .set_registered(&mut memory, alias, false)
        .unwrap();
    assert_eq!(notifications.len(), 1);
    assert_eq!(memory.read32(HEAD).unwrap(), second + 8);
    assert_eq!(memory.read32(second + 12).unwrap(), HEAD);
    // A second unregister uses a valid object but is an ordinary list no-op.
    notifications
        .set_registered(&mut memory, first, false)
        .unwrap();
    assert_eq!(notifications.len(), 1);
    notifications
        .set_registered(&mut memory, alias, true)
        .unwrap();
    assert_eq!(
        notifications.pending(&memory).unwrap()[0].registration,
        alias
    );
    notifications
        .set_registered(&mut memory, second, false)
        .unwrap();
    assert_eq!(memory.read32(HEAD + 4).unwrap(), alias + 8);
    notifications
        .set_registered(&mut memory, first, false)
        .unwrap();
    assert!(notifications.is_empty());
}

#[test]
fn pointer_and_cross_page_errors_do_not_insert_nodes_or_change_the_list() {
    let (mut notifications, mut memory) = setup();
    for address in [0, OBJECTS + 1, 0xffff_fffc, OBJECTS + 0xff8] {
        assert!(
            notifications
                .set_registered(&mut memory, address, true)
                .is_err()
        );
        assert!(notifications.is_empty());
        assert_eq!(memory.read32(HEAD).unwrap(), HEAD);
        assert_eq!(memory.read32(HEAD + 4).unwrap(), HEAD);
    }
    assert!(ShutdownNotifications::new(&mut memory, 0).is_err());
    assert!(ShutdownNotifications::new(&mut memory, 0xdead_0000).is_err());
    assert_eq!(
        notifications.set_registered(&mut memory, HEAD, true),
        Err(NotificationError::Invalid(
            "overlapping registration objects"
        ))
    );
    assert!(notifications.is_empty());
}

#[test]
fn corrupted_guest_links_are_observable_errors_before_any_followup_mutation() {
    let (mut notifications, mut memory) = setup();
    let first = object(&mut memory, 0, 1);
    let second = object(&mut memory, 1, 2);
    notifications
        .set_registered(&mut memory, first, true)
        .unwrap();
    memory.write32(first + 8, 0xdead_0000).unwrap();
    assert_eq!(
        notifications.set_registered(&mut memory, second, true),
        Err(NotificationError::CorruptList(first + 8))
    );
    assert_eq!(
        notifications.take_next_for_shutdown(&mut memory),
        Err(NotificationError::CorruptList(first + 8))
    );
    assert_eq!(notifications.len(), 1);
    assert_eq!(memory.read32(second + 8).unwrap(), 0);
    assert_eq!(memory.read32(HEAD).unwrap(), first + 8);
    assert_eq!(memory.read32(first + 8).unwrap(), 0xdead_0000);
}

#[test]
fn callback_fields_are_read_from_guest_memory_at_shutdown_not_cached_at_registration() {
    let (mut notifications, mut memory) = setup();
    let address = object(&mut memory, 0, 1);
    notifications
        .set_registered(&mut memory, address, true)
        .unwrap();
    memory.write32(address, CODE + 0x100).unwrap();
    memory.write32(address + 4, (-50i32) as u32).unwrap();
    let callback = notifications
        .take_next_for_shutdown(&mut memory)
        .unwrap()
        .unwrap();
    assert_eq!((callback.routine, callback.priority), (CODE + 0x100, -50));
    assert_eq!(memory.read32(MARKER).unwrap(), 0);
}

#[test]
fn readonly_existing_node_prevents_partial_head_or_other_node_mutation() {
    let (mut notifications, mut memory) = setup();
    let first = object(&mut memory, 0, 1);
    let second = OBJECTS + 4096;
    memory.map_virtual_zeroed(second, 4096).unwrap();
    memory.write32(second, CODE).unwrap();
    memory.write32(second + 4, 10).unwrap();
    notifications
        .set_registered(&mut memory, first, true)
        .unwrap();
    memory
        .protect_user_pages(OBJECTS, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    assert!(
        notifications
            .set_registered(&mut memory, second, true)
            .is_err()
    );
    assert_eq!(notifications.len(), 1);
    assert_eq!(memory.read32(HEAD).unwrap(), first + 8);
    assert_eq!(memory.read32(first + 8).unwrap(), HEAD);
    assert_eq!(memory.read32(second + 8).unwrap(), 0);
}
