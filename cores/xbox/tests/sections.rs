use std::sync::Arc;
use xbox::memory::{Memory, MemoryError, UserProtection};
use xbox::sections::{Error, SectionEffect, Sections};
use xbox::vmm::{Error as VmError, MEM_RESERVE, Vmm};
use xbox::xbe::{self, Executable};

const BASE: u32 = 0x10000;
const BOOT: u32 = 0x10200;
const A: u32 = BOOT + 56;
const B: u32 = A + 56;
const BOOT_COUNTER: u32 = 0x10380;
const A_HEAD: u32 = 0x10382;
const SHARED: u32 = 0x10384;
const B_TAIL: u32 = 0x10386;

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn fixture() -> Vec<u8> {
    let mut bytes = vec![0; 0x1300];
    bytes[..4].copy_from_slice(b"XBEH");
    for (at, value) in [
        (0x104, BASE),
        (0x108, 0x1000),
        (0x10c, 0x14000),
        (0x110, 0x178),
        (0x11c, 3),
        (0x120, BOOT),
        (0x128, 0x11000 ^ 0xa8fc57ab),
        (0x158, 0x5b6d40b6),
    ] {
        put(&mut bytes, at, value);
    }
    for (index, (flags, address, size, raw, name, head, tail)) in [
        (
            7,
            0x11000,
            0x1000,
            0x1000,
            0x10300,
            BOOT_COUNTER,
            BOOT_COUNTER,
        ),
        (1, 0x20000, 0x1800, 0x1100, 0x10310, A_HEAD, SHARED),
        (1, 0x21800, 0x1800, 0x1200, 0x10320, SHARED, B_TAIL),
    ]
    .into_iter()
    .enumerate()
    {
        let at = 0x200 + index * 56;
        for (offset, value) in [
            (0, flags),
            (4, address),
            (8, size),
            (12, raw),
            (16, 0x100),
            (20, name),
            (28, head),
            (32, tail),
        ] {
            put(&mut bytes, at + offset, value);
        }
    }
    bytes[0x300..0x306].copy_from_slice(b".boot\0");
    bytes[0x310..0x312].copy_from_slice(b"A\0");
    bytes[0x320..0x322].copy_from_slice(b"B\0");
    bytes[0x1000..0x1100].fill(0x33);
    bytes[0x1000] = 0xc3;
    bytes[0x1100..0x1200].fill(0x11);
    bytes[0x1200..0x1300].fill(0x22);
    bytes
}

fn base_memory(bytes: &[u8], exe: &Executable) -> Memory {
    let mut memory = Memory::new();
    memory
        .reserve_image(exe.base, exe.image_size, exe.header_size)
        .unwrap();
    memory
        .map_virtual_zeroed(exe.base, exe.header_size)
        .unwrap();
    memory
        .write_bytes(exe.base, &bytes[..exe.header_size as usize])
        .unwrap();
    memory
}

fn prepare(bytes: Vec<u8>) -> (Sections, Memory) {
    let exe = xbe::parse(&bytes).unwrap();
    let memory = base_memory(&bytes, &exe);
    let sections = Sections::new(&exe, Arc::from(bytes)).unwrap();
    (sections, memory)
}

fn setup() -> (Sections, Memory) {
    let (mut sections, mut memory) = prepare(fixture());
    sections.preload(&mut memory).unwrap();
    (sections, memory)
}

#[test]
fn preload_maps_only_selected_sections_and_initializes_observable_references() {
    let (mut sections, memory) = setup();
    assert!(sections.is_initialized());
    assert_eq!(memory.mapped_bytes(), 8192);
    assert_eq!(memory.read32(BOOT + 24), Ok(1));
    assert_eq!(memory.read16(BOOT_COUNTER), Ok(2));
    assert_eq!(memory.read32(A + 24), Ok(0));
    assert_eq!(memory.read16(SHARED), Ok(0));
    assert_eq!(memory.read8(0x11000), Ok(0xc3));
    assert_eq!(memory.read8(0x11100), Ok(0));
    assert!(!memory.is_ram_mapped(0x20000));
    let mut memory = memory;
    assert_eq!(
        sections.preload(&mut memory),
        Err(Error::AlreadyInitialized)
    );
}

#[test]
fn same_word_head_tail_has_delta_two_but_repeated_load_changes_only_dword() {
    let (mut sections, mut memory) = setup();
    memory.write8(0x11100, 0x99).unwrap();
    assert_eq!(
        sections.load(&mut memory, BOOT),
        Ok(SectionEffect {
            references: 2,
            loaded_pages: 0,
            freed_pages: 0
        })
    );
    assert_eq!(memory.read16(BOOT_COUNTER), Ok(2));
    assert_eq!(memory.read8(0x11100), Ok(0x99));
    assert_eq!(sections.unload(&mut memory, BOOT).unwrap().references, 1);
    assert_eq!(memory.read16(BOOT_COUNTER), Ok(2));
    assert_eq!(memory.read8(0x11100), Ok(0x99));
    assert_eq!(sections.unload(&mut memory, BOOT).unwrap().freed_pages, 1);
    assert_eq!(memory.read16(BOOT_COUNTER), Ok(0));
    assert!(!memory.is_ram_mapped(0x11000));
    assert_eq!(sections.load(&mut memory, BOOT).unwrap().loaded_pages, 1);
    assert_eq!(memory.read8(0x11000), Ok(0xc3));
    assert_eq!(memory.read8(0x11100), Ok(0));
}

#[test]
fn dynamic_shared_pages_preserve_neighbors_and_dirty_retained_bytes_until_reload() {
    let (mut sections, mut memory) = setup();
    assert_eq!(sections.load(&mut memory, A).unwrap().loaded_pages, 2);
    assert_eq!(sections.load(&mut memory, B).unwrap().loaded_pages, 1);
    assert_eq!(memory.read16(SHARED), Ok(2));
    assert_eq!(memory.read8(0x21800), Ok(0x22));
    memory.write8(0x21400, 0x99).unwrap();
    memory.write8(0x21801, 0x88).unwrap();
    let effect = sections.unload(&mut memory, A).unwrap();
    assert_eq!(effect.freed_pages, 1);
    assert!(!memory.is_ram_mapped(0x20000));
    assert!(memory.is_ram_mapped(0x21000));
    assert_eq!(memory.read8(0x21400), Ok(0x99));
    assert_eq!(memory.read8(0x21801), Ok(0x88));
    assert_eq!(memory.read16(SHARED), Ok(1));
    assert_eq!(sections.load(&mut memory, A).unwrap().loaded_pages, 1);
    assert_eq!(memory.read8(0x20000), Ok(0x11));
    assert_eq!(memory.read8(0x21400), Ok(0));
    assert_eq!(memory.read8(0x21801), Ok(0x88));
    sections.unload(&mut memory, A).unwrap();
    assert_eq!(sections.unload(&mut memory, B).unwrap().freed_pages, 2);
    assert_eq!(memory.mapped_bytes(), 8192);
}

#[test]
fn source_is_owned_and_reload_restores_original_raw_and_zero_filled_bss() {
    let bytes = fixture();
    let original: Arc<[u8]> = Arc::from(bytes);
    let exe = xbe::parse(&original).unwrap();
    let mut memory = base_memory(&original, &exe);
    let mut sections = Sections::new(&exe, original.clone()).unwrap();
    drop(original);
    sections.preload(&mut memory).unwrap();
    sections.load(&mut memory, A).unwrap();
    memory.fill_bytes(0x20000, 0x1800, 0xff).unwrap();
    sections.unload(&mut memory, A).unwrap();
    sections.load(&mut memory, A).unwrap();
    assert_eq!(memory.read32(0x20000), Ok(0x11111111));
    assert_eq!(memory.read32(0x20100), Ok(0));
    assert_eq!(memory.read8(0x217ff), Ok(0));
}

#[test]
fn pure_bss_section_ignores_unused_raw_offset_and_reloads_zeroes() {
    let mut bytes = fixture();
    put(&mut bytes, (B - BASE + 12) as usize, u32::MAX);
    put(&mut bytes, (B - BASE + 16) as usize, 0);
    let (mut sections, mut memory) = prepare(bytes);
    sections.preload(&mut memory).unwrap();
    sections.load(&mut memory, B).unwrap();
    assert_eq!(memory.read32(0x21800), Ok(0));
    assert_eq!(memory.read32(0x22ffc), Ok(0));
    memory.write32(0x21800, 0x12345678).unwrap();
    sections.unload(&mut memory, B).unwrap();
    sections.load(&mut memory, B).unwrap();
    assert_eq!(memory.read32(0x21800), Ok(0));
}

#[test]
fn image_reservation_survives_unload_and_blocks_vm_reuse_and_false_free_query() {
    let (mut sections, mut memory) = setup();
    sections.load(&mut memory, A).unwrap();
    sections.unload(&mut memory, A).unwrap();
    let mut vm = Vmm::new();
    assert_eq!(
        vm.allocate(&mut memory, 0x20000, 0, 4096, MEM_RESERVE, 4),
        Err(VmError::ConflictingAddresses)
    );
    assert_eq!(vm.query(&memory, 0x20000), Err(VmError::NotManaged));
    assert_eq!(
        vm.allocate(&mut memory, 0, 0, 4096, MEM_RESERVE, 4)
            .unwrap()
            .base,
        0x30000
    );
    assert_eq!(
        memory.next_user_occupied_range(0x1a000),
        Some((0x10000, 0x24000))
    );
    assert_eq!(memory.mapped_bytes(), 8192);
}

#[test]
fn partial_last_header_page_is_permanently_pinned_and_exact_fill_preserves_header_neighbors() {
    let mut bytes = fixture();
    put(&mut bytes, 0x108, 0x900);
    put(&mut bytes, 0x128, 0x10f00 ^ 0xa8fc57ab);
    put(&mut bytes, 0x204, 0x10f00);
    put(&mut bytes, 0x208, 0x200);
    put(&mut bytes, 0x220, A_HEAD); // Distinct endpoints on two different pages.
    // Give section A a separate counter so no pointer represents two pages.
    put(&mut bytes, (A - BASE + 28) as usize, 0x10388);
    let (mut sections, mut memory) = prepare(bytes);
    memory.fill_bytes(0x10900, 0x600, 0xaa).unwrap();
    sections.preload(&mut memory).unwrap();
    assert_eq!(memory.read8(0x10eff), Ok(0xaa));
    assert_eq!(memory.read8(0x10f00), Ok(0xc3));
    assert_eq!(sections.unload(&mut memory, BOOT).unwrap().freed_pages, 1);
    assert!(memory.is_ram_mapped(BASE));
    assert_eq!(memory.read8(0x10f00), Ok(0xc3)); // Shared header page is not zeroed.
    assert!(!memory.is_ram_mapped(0x11000));
    assert!(memory.decommit_user_pages(BASE, 4096).is_err());
    assert_eq!(memory.read32(BASE), Ok(0x48454258));
}

#[test]
fn late_preload_budget_failure_leaves_even_the_early_section_unloaded() {
    let mut bytes = fixture();
    put(&mut bytes, 0x11c, 2);
    put(&mut bytes, 0x10c, 0x3ff0000);
    put(&mut bytes, (A - BASE) as usize, 3);
    put(&mut bytes, (A - BASE + 8) as usize, 0x3fe0000);
    let (mut sections, mut memory) = prepare(bytes);
    assert_eq!(
        sections.preload(&mut memory),
        Err(Error::Memory(MemoryError::LimitExceeded))
    );
    assert!(!sections.is_initialized());
    assert_eq!(memory.mapped_bytes(), 4096);
    assert_eq!(memory.read32(BOOT + 24), Ok(0));
    assert_eq!(memory.read16(BOOT_COUNTER), Ok(0));
    assert!(!memory.is_ram_mapped(0x11000));
}

#[test]
fn protected_counter_preflight_prevents_allocations_or_early_reference_updates() {
    let (mut sections, mut memory) = prepare(fixture());
    memory
        .protect_user_pages(BASE, 4096, UserProtection::ReadOnly)
        .unwrap();
    assert!(matches!(
        sections.preload(&mut memory),
        Err(Error::Memory(MemoryError::Protection { .. }))
    ));
    assert_eq!(memory.mapped_bytes(), 4096);
    assert_eq!(memory.read32(BOOT + 24), Ok(0));
    assert_eq!(memory.read16(BOOT_COUNTER), Ok(0));
    memory
        .protect_user_pages(BASE, 4096, UserProtection::ReadWrite)
        .unwrap();
    sections.preload(&mut memory).unwrap();
}

#[test]
fn readonly_existing_shared_page_rejects_load_before_mapping_other_pages() {
    let (mut sections, mut memory) = setup();
    sections.load(&mut memory, B).unwrap();
    let mapped = memory.mapped_bytes();
    memory
        .protect_user_pages(0x21000, 4096, UserProtection::ReadOnly)
        .unwrap();
    assert!(matches!(
        sections.load(&mut memory, A),
        Err(Error::Memory(MemoryError::Protection { .. }))
    ));
    assert_eq!(memory.mapped_bytes(), mapped);
    assert!(!memory.is_ram_mapped(0x20000));
    assert_eq!(memory.read32(A + 24), Ok(0));
    assert_eq!(memory.read16(SHARED), Ok(1));
    assert_eq!(memory.read8(0x21800), Ok(0x22));
}

#[test]
fn corrupt_descriptors_counter_values_and_invalid_header_addresses_do_not_change_state() {
    let (mut sections, mut memory) = setup();
    assert_eq!(
        sections.load(&mut memory, A + 1),
        Err(Error::InvalidHeader { address: A + 1 })
    );
    assert_eq!(sections.unload(&mut memory, A), Err(Error::Unloaded));
    let mapped = memory.mapped_bytes();
    memory.write16(SHARED, 7).unwrap();
    assert!(matches!(
        sections.load(&mut memory, A),
        Err(Error::CorruptState(_))
    ));
    assert_eq!(memory.read16(SHARED), Ok(7));
    memory.write16(SHARED, 0).unwrap();
    memory.write32(A + 4, 0x21000).unwrap();
    assert!(matches!(
        sections.load(&mut memory, A),
        Err(Error::CorruptState(_))
    ));
    assert_eq!(memory.read32(A + 24), Ok(0));
    assert_eq!(memory.mapped_bytes(), mapped);
}

#[test]
fn invalid_source_counter_storage_and_unsupported_topologies_are_explicit() {
    for (at, value) in [(0x21c, 0), (0x21c, BOOT), (0x21c, BASE + 1), (0x218, 1)] {
        let mut bytes = fixture();
        put(&mut bytes, at, value);
        let exe = xbe::parse(&bytes).unwrap();
        assert!(matches!(
            Sections::new(&exe, Arc::from(bytes)),
            Err(Error::InvalidImage(_))
        ));
    }
    let mut bytes = fixture();
    put(&mut bytes, (A - BASE + 32) as usize, A_HEAD);
    let exe = xbe::parse(&bytes).unwrap();
    assert!(matches!(
        Sections::new(&exe, Arc::from(bytes)),
        Err(Error::UnsupportedTopology(_))
    ));
    let bytes = fixture();
    let mut exe = xbe::parse(&bytes).unwrap();
    exe.sections[1].virtual_size -= 1;
    assert!(matches!(
        Sections::new(&exe, Arc::from(bytes)),
        Err(Error::InvalidImage(_))
    ));
}

#[test]
fn memory_image_page_plan_and_fill_fail_atomically_and_keep_header_pin() {
    let mut memory = Memory::new();
    memory.reserve_image(BASE, 0x4000, 0x800).unwrap();
    assert_eq!(memory.mapped_bytes(), 0);
    memory
        .map_image_pages(&[BASE, BASE, BASE + 0x1000])
        .unwrap();
    assert_eq!(memory.mapped_bytes(), 8192);
    assert!(
        memory
            .map_image_pages(&[BASE + 0x2000, 0x90000000])
            .is_err()
    );
    assert!(!memory.is_ram_mapped(BASE + 0x2000));
    memory.fill_bytes(BASE + 0x1ffc, 4, 0xaa).unwrap();
    assert!(memory.fill_bytes(BASE + 0x1ffe, 4, 0).is_err());
    assert_eq!(memory.read32(BASE + 0x1ffc), Ok(0xaaaaaaaa));
    assert!(memory.decommit_image_pages(&[BASE + 0x1000, BASE]).is_err());
    assert_eq!(memory.mapped_bytes(), 8192);
    memory.decommit_image_pages(&[BASE + 0x1000]).unwrap();
    assert_eq!(memory.mapped_bytes(), 4096);
    assert!(memory.is_image_reserved(BASE + 0x2000));
}
