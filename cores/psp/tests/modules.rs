use psp::Memory;
use psp::elf;
use psp::kernel::Allocator;
use psp::memory::USER_BASE;
use psp::modules::{MAIN_MODULE_ID, ModuleError, ModuleManager, ModuleState};

const MAIN: u32 = USER_BASE + 0x4000;
#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

fn machine() -> (Memory, Allocator, ModuleManager) {
    let mut memory = Memory::new();
    let main = elf::load(&mut memory, &image(MAIN, false, "main", None, 0xd632_acdb)).unwrap();
    let allocator = Allocator::new(&main.segments);
    (memory, allocator, ModuleManager::new(main))
}

#[test]
fn main_module_has_stable_uid_and_address_lookup_includes_bss() {
    let (_, _, manager) = machine();
    assert_eq!(MAIN_MODULE_ID, 0x10);
    let main = manager.get(MAIN_MODULE_ID).unwrap();
    assert_eq!(main.state, ModuleState::Started);
    assert_eq!(main.start_entry(), Some(MAIN));
    assert_eq!(main.stop_entry(), None);
    assert_eq!(manager.lookup(MAIN + 0x2ff).unwrap().id, MAIN_MODULE_ID);
    assert!(manager.lookup(MAIN + 0x300).is_none());
}

#[test]
fn relocates_modules_into_free_ram_and_resolves_their_exports() {
    let (mut memory, mut allocator, mut manager) = machine();
    let before = allocator.total();
    let first = manager
        .load(
            &mut memory,
            &mut allocator,
            0x100,
            &image(0, true, "first", Some("FirstLib"), 0x1234),
        )
        .unwrap()
        .clone();
    let second = manager
        .load(
            &mut memory,
            &mut allocator,
            0x101,
            &image(0, true, "second", Some("SecondLib"), 0x5678),
        )
        .unwrap()
        .clone();
    assert_eq!(first.state, ModuleState::Loaded);
    let first_address = first.executable.segments[0].address;
    let second_address = second.executable.segments[0].address;
    assert_eq!(first_address, first.allocations[0].address);
    assert_ne!(first_address, second_address);
    assert!(!first.executable.has_entry());
    assert_eq!(first.executable.gp, Some(first_address + 0x150));
    assert_eq!(memory.read_u32(first_address).unwrap(), 13);
    assert_eq!(memory.read_u32(second_address).unwrap(), 13);
    assert_eq!(
        manager.lookup_export("FirstLib", 0x1234).unwrap().address,
        first_address
    );
    assert_eq!(manager.lookup(first_address + 0x2ff).unwrap().id, 0x100);
    assert_eq!(
        allocator.total(),
        before - first.allocations[0].size - second.allocations[0].size
    );
    assert_eq!(manager.modules().count(), 3);
}

#[test]
fn duplicate_exports_and_names_leave_live_memory_and_reservations_unchanged() {
    let (mut memory, mut allocator, mut manager) = machine();
    manager
        .load(
            &mut memory,
            &mut allocator,
            0x100,
            &image(0, true, "first", Some("Lib"), 0x1234),
        )
        .unwrap();
    let canary = USER_BASE + 0x400;
    memory.write_u32(canary, 0xfeed_beef).unwrap();
    let before = allocator.total();
    assert!(matches!(
        manager.load(
            &mut memory,
            &mut allocator,
            0x101,
            &image(0, true, "second", Some("Lib"), 0x1234)
        ),
        Err(ModuleError::DuplicateExport { .. })
    ));
    assert!(matches!(
        manager.load(
            &mut memory,
            &mut allocator,
            0x102,
            &image(0, true, "first", Some("Other"), 0x5678)
        ),
        Err(ModuleError::DuplicateName(_))
    ));
    assert_eq!(memory.read_u32(canary).unwrap(), 0xfeed_beef);
    assert_eq!(allocator.total(), before);
    assert_eq!(manager.modules().count(), 2);
}

#[test]
fn started_modules_must_be_stopped_before_unloading() {
    let (mut memory, mut allocator, mut manager) = machine();
    let initial = allocator.total();
    let allocation = manager
        .load(
            &mut memory,
            &mut allocator,
            0x100,
            &image(0, true, "first", Some("Lib"), 0x1234),
        )
        .unwrap()
        .allocations[0];
    manager.mark_started(0x100).unwrap();
    assert!(matches!(
        manager.unload(0x100, &mut allocator),
        Err(ModuleError::InvalidState { .. })
    ));
    manager.mark_stopped(0x100).unwrap();
    let removed = manager.unload(0x100, &mut allocator).unwrap();
    assert_eq!(removed.state, ModuleState::Stopped);
    assert_eq!(allocator.total(), initial);
    assert!(manager.get(0x100).is_none());
    assert!(manager.lookup_export("Lib", 0x1234).is_none());
    assert_eq!(
        allocator.allocate(allocation.size, 256, false, Some(allocation.address)),
        Some(allocation)
    );
    assert!(matches!(
        manager.unload(MAIN_MODULE_ID, &mut allocator),
        Err(ModuleError::MainModule)
    ));
}

#[test]
fn fixed_address_modules_cannot_overwrite_the_main_image() {
    let (mut memory, mut allocator, mut manager) = machine();
    let before = allocator.total();
    let bytes = image(MAIN, false, "bad", Some("Bad"), 1);
    assert!(matches!(
        manager.load(&mut memory, &mut allocator, 0x100, &bytes),
        Err(ModuleError::AddressConflict { .. })
    ));
    assert_eq!(memory.read_u32(MAIN).unwrap(), 13);
    assert_eq!(allocator.total(), before);
    // Defend the module map even if a caller supplies an allocator which
    // incorrectly considers the main module's memory free.
    let mut incorrect = Allocator::new(&[]);
    let available = incorrect.total();
    assert!(
        manager
            .load(&mut memory, &mut incorrect, 0x100, &bytes)
            .is_err()
    );
    assert_eq!(incorrect.total(), available);
    assert_eq!(memory.read_u32(MAIN).unwrap(), 13);
}

#[test]
fn failed_second_fixed_reservation_rolls_back_the_entire_plan() {
    let (mut memory, mut allocator, mut manager) = machine();
    let mut bytes = image(USER_BASE, false, "bad", Some("Bad"), 1);
    half(&mut bytes, 44, 2);
    for (at, value) in [
        (84, 1),
        (88, 0x380),
        (92, MAIN),
        (100, 4),
        (104, 4),
        (108, 6),
        (112, 4),
    ] {
        word(&mut bytes, at, value);
    }
    word(&mut bytes, 0x380, 0xaaaa_bbbb);
    memory.write_u32(USER_BASE, 0xfeed_beef).unwrap();
    let before = allocator.total();
    assert!(
        manager
            .load(&mut memory, &mut allocator, 0x100, &bytes)
            .is_err()
    );
    assert_eq!(allocator.total(), before);
    assert_eq!(memory.read_u32(USER_BASE).unwrap(), 0xfeed_beef);
    assert_eq!(memory.read_u32(MAIN).unwrap(), 13);
    assert_eq!(manager.modules().count(), 1);
}

#[test]
fn adjacent_fixed_segments_share_one_rounded_reservation() {
    let (mut memory, mut allocator, mut manager) = machine();
    let address = USER_BASE + 0x10000;
    let mut bytes = image(address, false, "fixed", Some("Fixed"), 1);
    word(&mut bytes, 68, 0x104);
    word(&mut bytes, 72, 0x104);
    half(&mut bytes, 44, 2);
    for (at, value) in [
        (84, 1),
        (88, 0x380),
        (92, address + 0x108),
        (100, 4),
        (104, 4),
        (108, 6),
        (112, 4),
    ] {
        word(&mut bytes, at, value);
    }
    word(&mut bytes, 0x380, 0xaaaa_bbbb);
    let loaded = manager
        .load(&mut memory, &mut allocator, 0x100, &bytes)
        .unwrap();
    assert_eq!(loaded.allocations.len(), 1);
    assert_eq!(loaded.allocations[0].size, 0x200);
    assert_eq!(memory.read_u32(address + 0x108).unwrap(), 0xaaaa_bbbb);
}

#[test]
fn malformed_modules_and_duplicate_uids_change_nothing() {
    let (mut memory, mut allocator, mut manager) = machine();
    let before = allocator.total();
    assert!(matches!(
        manager.load(&mut memory, &mut allocator, 0x100, b"not an ELF"),
        Err(ModuleError::Load(_))
    ));
    assert!(matches!(
        manager.load(&mut memory, &mut allocator, MAIN_MODULE_ID, b"not an ELF"),
        Err(ModuleError::DuplicateId(_))
    ));
    assert!(matches!(
        manager.load(&mut memory, &mut allocator, 0, b"not an ELF"),
        Err(ModuleError::InvalidId(0))
    ));
    assert_eq!(allocator.total(), before);
    assert_eq!(memory.read_u32(MAIN).unwrap(), 13);
    assert_eq!(manager.modules().count(), 1);
}

#[test]
fn preparation_records_format_and_reuses_the_same_decoded_image() {
    let prx = image(0, true, "module", None, 0xd632_acdb);
    let prepared = elf::prepare(&prx).unwrap();
    assert!(prepared.is_relocatable());
    assert_eq!(prepared.alignment(), 256);
    assert_eq!(prepared.bytes(), prx);
    let fixed = image(MAIN, false, "main", None, 0xd632_acdb);
    assert!(!elf::prepare(&fixed).unwrap().is_relocatable());
}

#[test]
fn no_memory_does_not_register_a_module_or_modify_the_machine() {
    let (mut memory, _, mut manager) = machine();
    let all = psp::elf::LoadedSegment {
        address: USER_BASE,
        size: psp::memory::USER_END - USER_BASE,
        flags: 7,
    };
    let mut allocator = Allocator::new(&[all]);
    assert!(matches!(
        manager.load(
            &mut memory,
            &mut allocator,
            0x100,
            &image(0, true, "first", Some("Lib"), 1)
        ),
        Err(ModuleError::NoMemory)
    ));
    assert_eq!(manager.modules().count(), 1);
    assert_eq!(memory.read_u32(MAIN).unwrap(), 13);
}

#[test]
fn exported_libraries_can_have_no_initialization_entry() {
    for sentinel in [0, u32::MAX] {
        let (mut memory, mut allocator, mut manager) = machine();
        let before = allocator.total();
        let mut bytes = image(0, true, "library", Some("OnlyExports"), 0x1234);
        word(&mut bytes, 24, sentinel);
        let module = manager
            .load(&mut memory, &mut allocator, 0x100, &bytes)
            .unwrap();
        assert_eq!(module.executable.entry, u32::MAX);
        assert!(!module.executable.has_entry());
        assert_eq!(module.start_entry(), None);
        let address = module.executable.segments[0].address;
        assert_eq!(memory.read_u32(address).unwrap(), 13);
        assert_eq!(
            manager
                .lookup_export("OnlyExports", 0x1234)
                .unwrap()
                .address,
            address
        );
        manager.unload(0x100, &mut allocator).unwrap();
        assert_eq!(allocator.total(), before);
    }
}
