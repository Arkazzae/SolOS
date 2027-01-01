use xbox::memory::{Memory, MemoryError, UserProtection};
use xbox::vmm::{
    Error, MEM_COMMIT, MEM_DECOMMIT, MEM_FREE, MEM_RELEASE, MEM_RESERVE, MEM_TOP_DOWN, Region,
    USER_END, Vmm,
};

fn reserve(vmm: &mut Vmm, memory: &mut Memory, size: u32) -> Region {
    vmm.allocate(memory, 0, 0, size, MEM_RESERVE, 4).unwrap()
}

#[test]
fn reservation_larger_than_ram_consumes_no_physical_pages() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = reserve(&mut vmm, &mut memory, 128 * 1024 * 1024);
    assert_eq!(memory.mapped_bytes(), 0);
    assert!(matches!(
        memory.read8(region.base),
        Err(MemoryError::Unmapped { .. })
    ));
    let info = vmm.query(&memory, region.base + 123).unwrap();
    assert_eq!(info.region_size, region.size);
    assert_eq!(info.state, MEM_RESERVE);
    assert_eq!(info.protect, 0);
    assert_eq!(info.allocation_protect, 4);
}

#[test]
fn ngb_heap_reserves_64k_and_commits_4k_incrementally_without_rezeroing() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = reserve(&mut vmm, &mut memory, 0x10000);
    assert_eq!(region.base & 0xffff, 0);
    assert_eq!(
        vmm.allocate(&mut memory, region.base, 0, 0x1000, MEM_COMMIT, 4),
        Ok(Region {
            base: region.base,
            size: 0x1000
        })
    );
    memory.write32(region.base, 0x12345678).unwrap();
    vmm.allocate(&mut memory, region.base + 0xfff, 0, 2, MEM_COMMIT, 4)
        .unwrap();
    assert_eq!(memory.mapped_bytes(), 8192);
    assert_eq!(memory.read32(region.base), Ok(0x12345678));
    assert_eq!(memory.read32(region.base + 4096), Ok(0));
    assert!(memory.read8(region.base + 8192).is_err());
}

#[test]
fn failed_commit_keeps_reservation_backing_bytes_and_permissions_unchanged() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = reserve(&mut vmm, &mut memory, 64 * 1024 * 1024);
    vmm.allocate(&mut memory, region.base, 0, 4096, MEM_COMMIT, 4)
        .unwrap();
    memory.write32(region.base, 0x11223344).unwrap();
    assert_eq!(
        vmm.allocate(&mut memory, region.base, 0, region.size, MEM_COMMIT, 1),
        Err(Error::Memory(MemoryError::LimitExceeded))
    );
    assert_eq!(memory.mapped_bytes(), 4096);
    assert_eq!(memory.read32(region.base), Ok(0x11223344));
    assert_eq!(vmm.query(&memory, region.base).unwrap().protect, 4);
    assert_eq!(
        vmm.query(&memory, region.base + 4096).unwrap().state,
        MEM_RESERVE
    );
}

#[test]
fn failed_reserve_and_commit_does_not_leave_a_phantom_reservation() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    assert!(matches!(
        vmm.allocate(
            &mut memory,
            0,
            0,
            64 * 1024 * 1024,
            MEM_RESERVE | MEM_COMMIT,
            4
        ),
        Err(Error::Memory(MemoryError::LimitExceeded))
    ));
    assert_eq!(memory.mapped_bytes(), 0);
    assert_eq!(reserve(&mut vmm, &mut memory, 4096).base, 0x10000);
}

#[test]
fn noaccess_is_still_occupied_and_physical_gpu_view_bypasses_user_permissions() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = vmm
        .allocate(&mut memory, 0, 0, 4096, MEM_RESERVE | MEM_COMMIT, 4)
        .unwrap();
    memory.write32(region.base, 0x12345678).unwrap();
    let physical = memory.physical_address(region.base).unwrap();
    let change = vmm.protect(&mut memory, region.base, 4096, 1).unwrap();
    assert_eq!(change.previous, 4);
    assert_eq!(
        memory.read32(region.base),
        Err(MemoryError::Protection {
            address: region.base,
            write: false
        })
    );
    assert_eq!(
        memory.check_write(region.base, 4),
        Err(MemoryError::Protection {
            address: region.base,
            write: true
        })
    );
    assert_eq!(memory.physical_address(region.base), Ok(physical));
    assert!(memory.is_ram_mapped(region.base));
    assert!(memory.is_ram_mapped(0x80000000 + physical));
    assert!(!memory.is_ram_mapped(xbox::nv2a::PRAMIN_BASE));
    assert_eq!(memory.read_physical32(physical), Ok(0x12345678));
    memory.write32(0x80000000 + physical, 0xabcdef12).unwrap();
    assert_ne!(reserve(&mut vmm, &mut memory, 4096).base, region.base);
    vmm.protect(&mut memory, region.base, 4096, 2).unwrap();
    assert_eq!(memory.read32(region.base), Ok(0xabcdef12));
    assert!(matches!(
        memory.write8(region.base, 0),
        Err(MemoryError::Protection { write: true, .. })
    ));
}

#[test]
fn execute_protection_values_keep_xbox_read_rights_and_original_query_metadata() {
    for protection in [2, 4, 0x10, 0x20, 0x40] {
        let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
        let region = vmm
            .allocate(&mut memory, 0, 0, 4096, MEM_COMMIT, protection)
            .unwrap();
        assert_eq!(memory.read32(region.base), Ok(0));
        assert_eq!(vmm.query(&memory, region.base).unwrap().protect, protection);
        assert_eq!(
            memory.write32(region.base, 7).is_ok(),
            matches!(protection, 4 | 0x40)
        );
    }
}

#[test]
fn protect_and_cross_page_write_preflight_before_any_change() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = reserve(&mut vmm, &mut memory, 12288);
    vmm.allocate(&mut memory, region.base, 0, 8192, MEM_COMMIT, 4)
        .unwrap();
    memory.write32(region.base + 4092, 0xaabbccdd).unwrap();
    assert_eq!(
        vmm.protect(&mut memory, region.base, 12288, 1),
        Err(Error::NotCommitted)
    );
    assert_eq!(memory.read32(region.base + 4092), Ok(0xaabbccdd));
    vmm.protect(&mut memory, region.base + 4096, 4096, 2)
        .unwrap();
    assert!(memory.write_bytes(region.base + 4094, &[0; 4]).is_err());
    assert_eq!(memory.read32(region.base + 4092), Ok(0xaabbccdd));
    assert_eq!(vmm.query(&memory, region.base).unwrap().region_size, 4096);
    assert_eq!(vmm.query(&memory, region.base + 4096).unwrap().protect, 2);
}

#[test]
fn decommit_releases_physical_payload_and_recommit_returns_zeroes() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = vmm
        .allocate(&mut memory, 0, 0, 8192, MEM_RESERVE | MEM_COMMIT, 4)
        .unwrap();
    memory.write32(region.base, 0x1234).unwrap();
    assert_eq!(
        vmm.free(&mut memory, region.base, 4096, MEM_DECOMMIT),
        Ok(Region {
            base: region.base,
            size: 4096
        })
    );
    assert_eq!(memory.mapped_bytes(), 4096);
    assert_eq!(vmm.query(&memory, region.base).unwrap().state, MEM_RESERVE);
    assert!(memory.read32(region.base).is_err());
    vmm.allocate(&mut memory, region.base, 0, 4096, MEM_COMMIT, 4)
        .unwrap();
    assert_eq!(memory.read32(region.base), Ok(0));
    vmm.free(&mut memory, region.base, 0, MEM_DECOMMIT).unwrap();
    assert_eq!(memory.mapped_bytes(), 0);
    assert_eq!(vmm.query(&memory, region.base).unwrap().state, MEM_RESERVE);
}

#[test]
fn decommit_preserves_explicit_identity_alias_and_never_reuses_pinned_backing() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = vmm
        .allocate(&mut memory, 0, 0, 4096, MEM_COMMIT, 4)
        .unwrap();
    let physical = memory.physical_address(region.base).unwrap();
    memory.map_zeroed(physical, 4096).unwrap();
    memory.write32(region.base, 0x11223344).unwrap();
    vmm.free(&mut memory, region.base, 0, MEM_RELEASE).unwrap();
    assert_eq!(memory.read32(physical), Ok(0x11223344));
    assert_eq!(memory.mapped_bytes(), 4096);
    let next = vmm
        .allocate(&mut memory, 0, 0, 4096, MEM_COMMIT, 4)
        .unwrap();
    assert_ne!(memory.physical_address(next.base).unwrap(), physical);
    assert_eq!(memory.read32(next.base), Ok(0));
}

#[test]
fn xbox_nonzero_partial_release_splits_reservations_and_preserves_neighbors() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = vmm
        .allocate(&mut memory, 0, 0, 12288, MEM_COMMIT, 4)
        .unwrap();
    memory.write32(region.base, 11).unwrap();
    memory.write32(region.base + 8192, 33).unwrap();
    vmm.free(&mut memory, region.base + 4096, 4096, MEM_RELEASE)
        .unwrap();
    assert_eq!(memory.mapped_bytes(), 8192);
    assert_eq!(memory.read32(region.base), Ok(11));
    assert_eq!(memory.read32(region.base + 8192), Ok(33));
    assert_eq!(
        vmm.query(&memory, region.base + 4096).unwrap().state,
        MEM_FREE
    );
    assert_eq!(
        vmm.query(&memory, region.base + 4096).unwrap().region_size,
        4096
    );
    assert_eq!(
        vmm.query(&memory, region.base + 8192)
            .unwrap()
            .allocation_base,
        region.base + 8192
    );
    vmm.free(&mut memory, region.base, 4096, MEM_RELEASE)
        .unwrap();
    vmm.free(&mut memory, region.base + 8192, 0, MEM_RELEASE)
        .unwrap();
    assert_eq!(memory.mapped_bytes(), 0);
}

#[test]
fn allocation_avoids_loader_mappings_even_when_they_are_noaccess() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    memory.map_virtual_zeroed(0x10000, 4096).unwrap();
    memory
        .protect_user_pages(0x10000, 4096, UserProtection::NoAccess)
        .unwrap();
    assert_eq!(reserve(&mut vmm, &mut memory, 4096).base, 0x20000);
    assert_eq!(
        vmm.allocate(&mut memory, 0x10000, 0, 4096, MEM_RESERVE, 4),
        Err(Error::ConflictingAddresses)
    );
    assert_eq!(vmm.query(&memory, 0x10000), Err(Error::NotManaged));
}

#[test]
fn foreign_mapping_inside_a_reservation_is_never_overwritten_or_freed() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = reserve(&mut vmm, &mut memory, 8192);
    memory.map_virtual_zeroed(region.base + 4096, 4096).unwrap();
    memory.write32(region.base + 4096, 0x12345678).unwrap();
    assert_eq!(
        vmm.allocate(&mut memory, region.base, 0, 8192, MEM_COMMIT, 4),
        Err(Error::ConflictingAddresses)
    );
    assert_eq!(
        vmm.free(&mut memory, region.base, 0, MEM_RELEASE),
        Err(Error::ConflictingAddresses)
    );
    assert_eq!(memory.mapped_bytes(), 4096);
    assert_eq!(memory.read32(region.base + 4096), Ok(0x12345678));
    assert!(memory.read32(region.base).is_err());
}

#[test]
fn top_down_and_zerobits_search_obey_alignment_and_existing_mappings() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    memory.map_virtual_zeroed(USER_END - 0x10000, 4096).unwrap();
    let top = vmm
        .allocate(&mut memory, 0, 0, 4096, MEM_RESERVE | MEM_TOP_DOWN, 4)
        .unwrap();
    assert_eq!(top.base, USER_END - 0x20000);
    let low = vmm
        .allocate(&mut memory, 0, 12, 4096, MEM_RESERVE | MEM_TOP_DOWN, 4)
        .unwrap();
    assert_eq!(low.base & 0xffff, 0);
    assert!(low.base + low.size <= 1 << 20);
    assert!(
        vmm.allocate(&mut memory, 0, 21, 4096, MEM_RESERVE, 4)
            .is_err()
    );
}

#[test]
fn unsupported_flags_ranges_and_cross_reservation_frees_are_atomic_errors() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    for (flags, protect) in [
        (MEM_COMMIT | 0x800000, 4),
        (MEM_COMMIT, 0x104),
        (MEM_COMMIT, 8),
    ] {
        assert!(
            vmm.allocate(&mut memory, 0, 0, 4096, flags, protect)
                .is_err()
        );
    }
    assert!(
        vmm.allocate(&mut memory, 0xfffff000, 0, 8192, MEM_RESERVE, 4)
            .is_err()
    );
    assert!(vmm.allocate(&mut memory, 0, 0, 0, MEM_RESERVE, 4).is_err());
    let first = reserve(&mut vmm, &mut memory, 4096);
    let second = reserve(&mut vmm, &mut memory, 4096);
    assert_eq!(
        vmm.free(
            &mut memory,
            first.base,
            second.base - first.base + 4096,
            MEM_RELEASE
        ),
        Err(Error::NotReserved)
    );
    assert_eq!(vmm.query(&memory, first.base).unwrap().state, MEM_RESERVE);
    assert_eq!(vmm.query(&memory, second.base).unwrap().state, MEM_RESERVE);
    assert_eq!(memory.mapped_bytes(), 0);
}

#[test]
fn query_serializes_exactly_seven_xbox_dwords() {
    let (mut vmm, mut memory) = (Vmm::new(), Memory::new());
    let region = vmm
        .allocate(&mut memory, 0, 0, 4096, MEM_COMMIT, 0x40)
        .unwrap();
    let info = vmm.query(&memory, region.base + 4).unwrap();
    let words: Vec<_> = info
        .to_le_bytes()
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    assert_eq!(
        words,
        [
            region.base,
            region.base,
            0x40,
            4096,
            MEM_COMMIT,
            0x40,
            0x20000
        ]
    );
}
