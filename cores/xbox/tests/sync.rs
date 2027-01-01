use xbox::memory::Memory;
use xbox::sync::{self, CriticalSections, EnterOutcome, SyncError};

const SECTION: u32 = 0x10000;
const THREAD_A: u32 = 0x81000000;
const THREAD_B: u32 = 0x81001000;
const THREAD_C: u32 = 0x81002000;

fn setup() -> (Memory, CriticalSections) {
    let mut memory = Memory::new();
    memory.map_zeroed(SECTION, 4096).unwrap();
    let mut locks = CriticalSections::default();
    locks.initialize(&mut memory, SECTION).unwrap();
    (memory, locks)
}

fn snapshot(memory: &Memory) -> [u8; 28] {
    let mut bytes = [0; 28];
    memory.read_bytes(SECTION, &mut bytes).unwrap();
    bytes
}

#[test]
fn initialize_matches_the_real_ngb_static_critical_section() {
    let (memory, _) = setup();
    assert_eq!(memory.read32(SECTION).unwrap(), 0x00040001);
    assert_eq!(memory.read32(SECTION + 4).unwrap(), 0);
    assert_eq!(memory.read32(SECTION + 8).unwrap(), SECTION + 8);
    assert_eq!(memory.read32(SECTION + 12).unwrap(), SECTION + 8);
    let state = sync::inspect(&memory, SECTION).unwrap();
    assert_eq!(state.lock_count, -1);
    assert_eq!(state.recursion_count, 0);
    assert_eq!(state.owning_thread, 0);
}

#[test]
fn virtual_and_cached_physical_views_share_one_wait_queue() {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(SECTION, 4096).unwrap();
    let physical = memory.physical_address(SECTION).unwrap();
    assert_ne!(physical, SECTION);
    let cached = 0x80000000 + physical;
    let mut locks = CriticalSections::default();
    locks.initialize(&mut memory, SECTION).unwrap();
    assert_eq!(
        locks.enter(&mut memory, SECTION, THREAD_A).unwrap(),
        EnterOutcome::Acquired
    );
    assert_eq!(
        locks.enter(&mut memory, cached, THREAD_B).unwrap(),
        EnterOutcome::Blocked { owner: THREAD_A }
    );
    assert_eq!(locks.waiting_on(THREAD_B), Some(physical));
    assert_eq!(
        locks.leave(&mut memory, SECTION, THREAD_A).unwrap(),
        Some(THREAD_B)
    );
    assert_eq!(
        sync::inspect(&memory, cached).unwrap().owning_thread,
        THREAD_B
    );
    assert_eq!(locks.leave(&mut memory, cached, THREAD_B).unwrap(), None);
    assert_eq!(sync::inspect(&memory, SECTION).unwrap().lock_count, -1);
}

#[test]
fn a_guest_static_initializer_works_without_any_host_registration() {
    let mut memory = Memory::new();
    memory.map_zeroed(SECTION, 4096).unwrap();
    for (offset, value) in [
        (0, 0x00040001),
        (8, SECTION + 8),
        (12, SECTION + 8),
        (16, u32::MAX),
    ] {
        memory.write32(SECTION + offset, value).unwrap();
    }
    let mut locks = CriticalSections::default();
    assert_eq!(
        locks.enter(&mut memory, SECTION, THREAD_A).unwrap(),
        EnterOutcome::Acquired
    );
    assert_eq!(memory.read32(SECTION + 24).unwrap(), THREAD_A);
    assert_eq!(memory.read32(SECTION + 16).unwrap(), 0);
}

#[test]
fn recursion_counts_every_enter_and_only_final_leave_wakes_the_waiter() {
    let (mut memory, mut locks) = setup();
    locks.enter(&mut memory, SECTION, THREAD_A).unwrap();
    assert!(locks.try_enter(&mut memory, SECTION, THREAD_A).unwrap());
    assert_eq!(
        locks.enter(&mut memory, SECTION, THREAD_B).unwrap(),
        EnterOutcome::Blocked { owner: THREAD_A }
    );
    let state = sync::inspect(&memory, SECTION).unwrap();
    assert_eq!((state.lock_count, state.recursion_count), (2, 2));
    assert_eq!(locks.leave(&mut memory, SECTION, THREAD_A).unwrap(), None);
    assert_eq!(
        sync::inspect(&memory, SECTION).unwrap().owning_thread,
        THREAD_A
    );
    assert_eq!(locks.waiting_on(THREAD_B), Some(SECTION));
    assert_eq!(
        locks.leave(&mut memory, SECTION, THREAD_A).unwrap(),
        Some(THREAD_B)
    );
    let state = sync::inspect(&memory, SECTION).unwrap();
    assert_eq!(
        (state.lock_count, state.recursion_count, state.owning_thread),
        (0, 1, THREAD_B)
    );
    assert_eq!(locks.waiting_on(THREAD_B), None);
    assert_eq!(locks.leave(&mut memory, SECTION, THREAD_B).unwrap(), None);
    assert_eq!(sync::inspect(&memory, SECTION).unwrap().lock_count, -1);
}

#[test]
fn contended_try_enter_does_not_mutate_the_guest_or_add_a_waiter() {
    let (mut memory, mut locks) = setup();
    locks.enter(&mut memory, SECTION, THREAD_A).unwrap();
    let before = snapshot(&memory);
    assert!(!locks.try_enter(&mut memory, SECTION, THREAD_B).unwrap());
    assert_eq!(snapshot(&memory), before);
    assert_eq!(locks.waiting_on(THREAD_B), None);
    assert_eq!(locks.leave(&mut memory, SECTION, THREAD_A).unwrap(), None);
    assert!(locks.try_enter(&mut memory, SECTION, THREAD_B).unwrap());
}

#[test]
fn fifo_handoff_grants_exactly_one_waiter_and_prevents_lock_stealing() {
    let (mut memory, mut locks) = setup();
    locks.enter(&mut memory, SECTION, THREAD_A).unwrap();
    locks.enter(&mut memory, SECTION, THREAD_B).unwrap();
    locks.enter(&mut memory, SECTION, THREAD_C).unwrap();
    assert_eq!(
        locks.leave(&mut memory, SECTION, THREAD_A).unwrap(),
        Some(THREAD_B)
    );
    assert!(!locks.try_enter(&mut memory, SECTION, THREAD_A).unwrap());
    assert_eq!(locks.waiting_on(THREAD_C), Some(SECTION));
    assert_eq!(
        locks.leave(&mut memory, SECTION, THREAD_B).unwrap(),
        Some(THREAD_C)
    );
    assert_eq!(locks.leave(&mut memory, SECTION, THREAD_C).unwrap(), None);
    assert_eq!(sync::inspect(&memory, SECTION).unwrap().owning_thread, 0);
}

#[test]
fn physical_and_cached_aliases_share_the_same_wait_queue() {
    let (mut memory, mut locks) = setup();
    let alias = SECTION | 0x80000000;
    locks.enter(&mut memory, SECTION, THREAD_A).unwrap();
    locks.enter(&mut memory, alias, THREAD_B).unwrap();
    assert_eq!(locks.waiting_on(THREAD_B), Some(SECTION));
    assert_eq!(
        locks.leave(&mut memory, SECTION, THREAD_A).unwrap(),
        Some(THREAD_B)
    );
    assert_eq!(
        sync::inspect(&memory, alias).unwrap().owning_thread,
        THREAD_B
    );
    locks.leave(&mut memory, alias, THREAD_B).unwrap();
    assert_eq!(sync::inspect(&memory, SECTION).unwrap().lock_count, -1);
}

#[test]
fn non_owner_leave_repeated_wait_and_reinitialization_do_not_corrupt_state() {
    let (mut memory, mut locks) = setup();
    locks.enter(&mut memory, SECTION, THREAD_A).unwrap();
    locks.enter(&mut memory, SECTION, THREAD_B).unwrap();
    let before = snapshot(&memory);
    assert!(matches!(
        locks.leave(&mut memory, SECTION, THREAD_B),
        Err(SyncError::NotOwner { .. })
    ));
    assert!(locks.enter(&mut memory, SECTION, THREAD_B).is_err());
    assert!(locks.initialize(&mut memory, SECTION).is_err());
    assert_eq!(snapshot(&memory), before);
    assert_eq!(
        locks.leave(&mut memory, SECTION, THREAD_A).unwrap(),
        Some(THREAD_B)
    );
}

#[test]
fn invalid_ranges_uninitialized_objects_and_counter_overflow_fail_without_mutation() {
    let (mut memory, mut locks) = setup();
    let before = snapshot(&memory);
    for address in [0, SECTION + 1, SECTION + 4096 - 24, 0xfffffff0, 0xdead0000] {
        assert!(locks.enter(&mut memory, address, THREAD_A).is_err());
        assert!(locks.initialize(&mut memory, address).is_err());
    }
    assert!(locks.enter(&mut memory, SECTION, 0).is_err());
    assert_eq!(snapshot(&memory), before);
    memory.write_bytes(SECTION, &[0; 28]).unwrap();
    assert!(locks.enter(&mut memory, SECTION, THREAD_A).is_err());
    locks.initialize(&mut memory, SECTION).unwrap();
    memory.write32(SECTION + 16, i32::MAX as u32).unwrap();
    memory.write32(SECTION + 20, i32::MAX as u32).unwrap();
    memory.write32(SECTION + 24, THREAD_A).unwrap();
    let before = snapshot(&memory);
    assert!(locks.enter(&mut memory, SECTION, THREAD_A).is_err());
    assert_eq!(snapshot(&memory), before);
}
