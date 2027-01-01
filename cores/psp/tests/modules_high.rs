use psp::kernel::Allocator;
use psp::memory::{USER_BASE, USER_END};
use psp::modules::{ModuleError, ModuleManager, ModulePlacement};
use psp::{LoadedSegment, Memory, elf};
#[path = "common/module_image.rs"]
mod module_image;
use module_image::{image, word};
const MAIN: u32 = USER_BASE + 0x4000;
fn setup() -> (Memory, Allocator, ModuleManager) {
    let mut memory = Memory::new();
    let main = elf::load(&mut memory, &image(MAIN, false, "main", None, 0xd632_acdb)).unwrap();
    let allocator = Allocator::new(&main.segments);
    (memory, allocator, ModuleManager::new(main))
}

#[test]
fn high_placement_changes_address_and_respects_alignment_and_live_reservations() {
    let (mut memory, mut allocator, mut manager) = setup();
    let stack = allocator.allocate(0x4000, 256, true, None).unwrap();
    memory.write_u32(stack.address, 0x12345678).unwrap();
    let low = manager
        .load(
            &mut memory,
            &mut allocator,
            0x100,
            &image(0, true, "low", None, 0x100),
        )
        .unwrap()
        .clone();
    let mut high_image = image(0, true, "high", None, 0x101);
    word(&mut high_image, 80, 0x1000);
    let high = manager
        .load_with_placement(
            &mut memory,
            &mut allocator,
            0x101,
            &high_image,
            ModulePlacement::High,
        )
        .unwrap()
        .clone();
    let low_address = low.executable.segments[0].address;
    let high_address = high.executable.segments[0].address;
    assert_eq!(low_address, USER_BASE);
    assert!(high_address > low_address + 0x100000);
    assert_eq!(high_address & 0xfff, 0);
    assert!(high.allocations[0].address + high.allocations[0].size <= stack.address);
    assert_eq!(memory.read_u32(high_address).unwrap(), 13);
    assert_eq!(high.executable.gp, Some(high_address + 0x150));
    assert_eq!(memory.read_u32(stack.address).unwrap(), 0x12345678);
    assert_eq!(memory.read_u32(MAIN).unwrap(), 13);
    for (i, module) in manager.modules().enumerate() {
        for other in manager.modules().skip(i + 1) {
            for first in &module.allocations {
                for second in &other.allocations {
                    assert!(
                        first.address + first.size <= second.address
                            || second.address + second.size <= first.address
                    );
                }
            }
        }
    }
}

#[test]
fn failed_high_placement_does_not_consume_ram_uid_or_write_guest_bytes() {
    let (mut memory, mut allocator, mut manager) = setup();
    manager
        .load(
            &mut memory,
            &mut allocator,
            0x100,
            &image(0, true, "duplicate", Some("shared"), 0x100),
        )
        .unwrap();
    let before = allocator.total();
    let generation = memory.write_generation();
    let mut expected = allocator.clone();
    let next_high = expected.allocate(0x300, 256, true, None).unwrap();
    assert!(matches!(
        manager.load_with_placement(
            &mut memory,
            &mut allocator,
            0x101,
            &image(0, true, "duplicate", None, 0x101),
            ModulePlacement::High
        ),
        Err(ModuleError::DuplicateName(_))
    ));
    assert!(matches!(
        manager.load_with_placement(
            &mut memory,
            &mut allocator,
            0x102,
            &image(0, true, "other", Some("shared"), 0x100),
            ModulePlacement::High
        ),
        Err(ModuleError::DuplicateExport { .. })
    ));
    assert!(
        manager
            .load_with_placement(
                &mut memory,
                &mut allocator,
                0x103,
                b"invalid",
                ModulePlacement::High
            )
            .is_err()
    );
    assert_eq!(allocator.total(), before);
    assert_eq!(memory.write_generation(), generation);
    assert_eq!(manager.modules().count(), 2);
    assert_eq!(allocator.allocate(0x300, 256, true, None), Some(next_high));
}

#[test]
fn high_placement_reports_no_memory_without_partial_reservation() {
    let (mut memory, _, mut manager) = setup();
    let mut allocator = Allocator::new(&[LoadedSegment {
        address: USER_BASE,
        size: USER_END - USER_BASE,
        flags: 7,
    }]);
    let generation = memory.write_generation();
    assert_eq!(
        manager
            .load_with_placement(
                &mut memory,
                &mut allocator,
                0x100,
                &image(0, true, "high", None, 0x100),
                ModulePlacement::High
            )
            .unwrap_err(),
        ModuleError::NoMemory
    );
    assert_eq!(memory.write_generation(), generation);
    assert_eq!(manager.modules().count(), 1);
    assert_eq!(allocator.total(), 0);
}

#[test]
fn high_policy_does_not_relocate_a_fixed_address_executable() {
    let (mut memory, mut allocator, mut manager) = setup();
    let address = MAIN + 0x10000;
    let module = manager
        .load_with_placement(
            &mut memory,
            &mut allocator,
            0x100,
            &image(address, false, "fixed", None, 0x100),
            ModulePlacement::High,
        )
        .unwrap();
    assert_eq!(module.executable.entry, address);
    assert_eq!(module.allocations[0].address, address);
    assert_eq!(memory.read_u32(address).unwrap(), 13);
}
