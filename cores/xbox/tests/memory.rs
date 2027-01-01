use xbox::memory::{MAX_MAPPED_BYTES, Memory, MemoryError};
use xbox::nv2a::{DmaStatus, Error as Nv2aError, MMIO_BASE, PRAMIN_BASE, reg};

#[test]
fn unaligned_cross_page_values_are_little_endian() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 8192).unwrap();
    memory.write32(0x1ffe, 0x12345678).unwrap();
    assert_eq!(memory.read8(0x1ffe), Ok(0x78));
    assert_eq!(memory.read16(0x1fff), Ok(0x3456));
    assert_eq!(memory.read32(0x1ffe), Ok(0x12345678));
}

#[test]
fn failed_cross_page_write_keeps_the_first_page_unchanged() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 4096).unwrap();
    memory.write8(0x1fff, 0xab).unwrap();
    assert_eq!(
        memory.write16(0x1fff, 0x1234),
        Err(MemoryError::Unmapped { address: 0x2000 })
    );
    assert_eq!(memory.read8(0x1fff), Ok(0xab));
}

#[test]
fn overlapping_mappings_preserve_data_and_do_not_double_charge() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 4096).unwrap();
    memory.write32(0x1100, 0xabcdef01).unwrap();
    memory.map_zeroed(0x1800, 4096).unwrap();
    assert_eq!(memory.mapped_bytes(), 8192);
    assert_eq!(memory.read32(0x1100), Ok(0xabcdef01));
}

#[test]
fn last_address_is_usable_but_ranges_cannot_wrap() {
    let mut memory = Memory::new();
    memory.map_zeroed(0xfffff000, 4096).unwrap();
    memory.write8(u32::MAX, 42).unwrap();
    assert_eq!(memory.read8(u32::MAX), Ok(42));
    assert_eq!(memory.read16(u32::MAX), Err(MemoryError::AddressOverflow));
    assert_eq!(
        memory.map_zeroed(u32::MAX, 2),
        Err(MemoryError::AddressOverflow)
    );
}

#[test]
fn huge_guest_mapping_is_rejected_before_allocation() {
    let mut memory = Memory::new();
    assert_eq!(
        memory.map_zeroed(0, MAX_MAPPED_BYTES as u32 + 1),
        Err(MemoryError::LimitExceeded)
    );
    assert_eq!(memory.mapped_bytes(), 0);
    assert_eq!(memory.read8(0), Err(MemoryError::Unmapped { address: 0 }));
}

#[test]
fn cached_kernel_ram_alias_shares_bytes_and_allocation_with_physical_ram() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x8100_0000, 8192).unwrap();
    memory.write32(0x8100_0ffe, 0x12345678).unwrap();
    assert_eq!(memory.read_physical32(0x0100_0ffe), Ok(0x12345678));
    assert_eq!(
        memory.read32(0x0100_0ffe),
        Err(MemoryError::Unmapped {
            address: 0x0100_0ffe
        })
    );
    memory.map_zeroed(0x0100_0000, 8192).unwrap(); // Explicit identity CPU view.
    memory.write16(0x0100_1000, 0xbeef).unwrap();
    assert_eq!(memory.read32(0x8100_0ffe), Ok(0xbeef5678));
    memory.map_zeroed(0x0100_0000, 8192).unwrap();
    assert_eq!(memory.mapped_bytes(), 8192);
    assert_eq!(memory.read16(0x8100_1000), Ok(0xbeef));
}

#[test]
fn alias_applies_only_to_the_retail_ram_window() {
    let mut memory = Memory::new();
    memory.map_zeroed(0, 4096).unwrap();
    assert_eq!(memory.read8(0x8000_0000), Ok(0));
    assert!(memory.read8(0x8400_0000).is_err());
    assert!(memory.read8(0xfd00_0000).is_err());
    assert_eq!(Memory::physical_alias(0x83ff_ffff), 0x03ff_ffff);
    assert_eq!(Memory::physical_alias(0x8400_0000), 0x8400_0000);
}

#[test]
fn enabling_nv2a_preserves_device_state_and_uses_no_guest_ram_pages() {
    let mut memory = Memory::new();
    assert!(memory.nv2a().is_none());
    assert!(matches!(
        memory.read32(PRAMIN_BASE),
        Err(MemoryError::Device { .. })
    ));
    memory.enable_nv2a();
    memory.write32(PRAMIN_BASE + 12, 0x12345678).unwrap();
    memory.enable_nv2a();
    assert_eq!(memory.read32(PRAMIN_BASE + 12), Ok(0x12345678));
    assert!(memory.nv2a().is_some());
    assert_eq!(memory.mapped_bytes(), 0);
}

#[test]
fn nv2a_range_cannot_become_zero_filled_ram_even_before_enabling_gpu() {
    let mut memory = Memory::new();
    assert!(matches!(
        memory.map_zeroed(MMIO_BASE, 4096),
        Err(MemoryError::Device { .. })
    ));
    assert!(matches!(
        memory.map_zeroed(MMIO_BASE - 4096, 8192),
        Err(MemoryError::Device { .. })
    ));
    assert_eq!(memory.mapped_bytes(), 0);
    assert!(memory.read8(MMIO_BASE - 1).is_err());
    memory.enable_nv2a();
    assert!(matches!(
        memory.map_zeroed(PRAMIN_BASE, 4096),
        Err(MemoryError::Device { .. })
    ));
}

#[test]
fn narrow_reads_take_part_of_a_register_and_narrow_or_bulk_writes_fail() {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    memory.write32(PRAMIN_BASE, 0xdeadbeef).unwrap();
    // Registers have no read side effects: a byte or word read is part of
    // the DWORD, as Direct3D's byte reads of the PLL registers expect.
    assert_eq!(memory.read8(PRAMIN_BASE + 1), Ok(0xbe));
    assert_eq!(memory.read16(PRAMIN_BASE + 2), Ok(0xdead));
    assert!(matches!(
        memory.read16(PRAMIN_BASE + 3),
        Err(MemoryError::Device { .. })
    ));
    assert!(matches!(
        memory.write8(PRAMIN_BASE, 0),
        Err(MemoryError::Device { .. })
    ));
    assert!(matches!(
        memory.write16(PRAMIN_BASE, 0),
        Err(MemoryError::Device { .. })
    ));
    let mut output = [0xaa; 4];
    assert!(matches!(
        memory.read_bytes(PRAMIN_BASE, &mut output),
        Err(MemoryError::Device { .. })
    ));
    assert_eq!(output, [0xaa; 4]);
    assert!(matches!(
        memory.write_bytes(PRAMIN_BASE, &[0; 4]),
        Err(MemoryError::Device { .. })
    ));
    assert_eq!(memory.read32(PRAMIN_BASE), Ok(0xdeadbeef));
}

#[test]
fn cross_boundary_and_unaligned_device_writes_are_atomic_errors() {
    let mut memory = Memory::new();
    memory.map_zeroed(MMIO_BASE - 4096, 4096).unwrap();
    memory.write8(MMIO_BASE - 1, 0xab).unwrap();
    memory.enable_nv2a();
    assert!(matches!(
        memory.read16(MMIO_BASE - 1),
        Err(MemoryError::Device { .. })
    ));
    assert!(matches!(
        memory.write16(MMIO_BASE - 1, 0x1234),
        Err(MemoryError::Device { .. })
    ));
    assert!(matches!(
        memory.write32(MMIO_BASE - 1, 0x12345678),
        Err(MemoryError::Device { .. })
    ));
    assert_eq!(memory.read8(MMIO_BASE - 1), Ok(0xab));
    memory.write32(PRAMIN_BASE, 0x11223344).unwrap();
    assert!(matches!(
        memory.write32(PRAMIN_BASE + 1, 0),
        Err(MemoryError::Device { .. })
    ));
    assert_eq!(memory.read32(PRAMIN_BASE), Ok(0x11223344));
}

fn dma_memory(words: &[u32]) -> Memory {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    for (register, value) in [
        (reg::PMC_ENABLE, 1 << 8),
        (reg::MODE, 1),
        (reg::PUSH1, 0x100),
        (reg::PUSH0, 1),
        (reg::DMA_PUSH, 1),
        (reg::DMA_INSTANCE, 0x20),
        (reg::DMA_PUT, words.len() as u32 * 4),
        (reg::RAMHT, 0x100),
        (PRAMIN_BASE + 0x200, 0xb002),
        (PRAMIN_BASE + 0x204, 4095),
        (PRAMIN_BASE + 0x208, 0x1003),
        (PRAMIN_BASE + 0x10010, 0xa097),
        (PRAMIN_BASE + 0x10014, 0x80010030),
        (PRAMIN_BASE + 0x300, 0x97),
    ] {
        memory.write32(register, value).unwrap();
    }
    if !words.is_empty() {
        memory.map_zeroed(0x80001000, 4096).unwrap();
        for (index, &word) in words.iter().enumerate() {
            memory.write32(0x80001000 + index as u32 * 4, word).unwrap();
        }
    }
    memory
}

#[test]
fn gpu_dma_reads_exact_cpu_cached_alias_bytes_and_keeps_device_attached() {
    let mut memory = dma_memory(&[0x40000, 0xa097, 0x40000 | 0x1d90, 0xabcdef01]);
    assert_eq!(memory.read_physical32(0x100c), Ok(0xabcdef01));
    // A later CPU write through the cached alias must be visible immediately
    // to GPU physical DMA, without copying a separate VRAM representation.
    memory.write32(0x8000100c, 0x12345678).unwrap();
    let result = memory.process_nv2a(32).unwrap();
    assert_eq!(result.status, DmaStatus::Idle);
    assert_eq!(
        (result.commands[1].method, result.commands[1].parameter),
        (0x1d90, 0x12345678)
    );
    assert_eq!(memory.read32(reg::DMA_GET), Ok(16));
    assert_eq!(memory.mapped_bytes(), 4096);
    assert!(memory.nv2a().is_some());
}

#[test]
fn dma_fault_keeps_device_and_previously_captured_methods_available() {
    let mut memory = dma_memory(&[0x40000, 0xa097, 0x80000000]);
    assert_eq!(
        memory.process_nv2a(32),
        Err(Nv2aError::InvalidCommand {
            get: 8,
            word: 0x80000000
        })
    );
    assert!(memory.nv2a().is_some());
    assert_eq!(memory.read32(reg::DMA_GET), Ok(8));
    assert_eq!(memory.read32(reg::DMA_STATE).unwrap() >> 29, 4);
    let pending = memory.nv2a_mut().unwrap().take_pending_methods();
    assert_eq!((pending.len(), pending[0].parameter), (1, 0xa097));
    assert_eq!(
        memory.process_nv2a(32),
        Err(Nv2aError::DmaHalted { code: 4 })
    );
    assert!(memory.nv2a().is_some());
}

#[test]
fn dma_with_unmapped_ram_restores_device_after_callback_error() {
    let mut memory = dma_memory(&[]);
    memory.write32(reg::DMA_PUT, 4).unwrap();
    assert_eq!(
        memory.process_nv2a(32),
        Err(Nv2aError::Ram { address: 0x1000 })
    );
    assert!(memory.nv2a().is_some());
    assert_eq!(memory.read32(reg::DMA_STATE).unwrap() >> 29, 6);
}

#[test]
fn user_xbe_and_cached_kernel_pe_have_independent_physical_pages() {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(0x10000, 8192).unwrap();
    memory.write32(0x1003c, 0x178).unwrap();
    memory.map_zeroed(0x80010000, 8192).unwrap();
    memory.write32(0x8001003c, 0x80).unwrap();
    assert_eq!(memory.read32(0x1003c), Ok(0x178));
    assert_eq!(memory.read32(0x8001003c), Ok(0x80));
    let user_physical = memory.physical_address(0x1003c).unwrap();
    assert!(user_physical >= 1024 * 1024);
    assert_ne!(user_physical, 0x1003c);
    assert_eq!(memory.physical_address(0x8001003c), Ok(0x1003c));
    assert_eq!(memory.read_physical32(user_physical), Ok(0x178));
    assert_eq!(memory.read_physical32(0x1003c), Ok(0x80));
    assert_eq!(memory.mapped_bytes(), 4 * 4096);
}

#[test]
fn cached_physical_backing_does_not_implicitly_map_user_va() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x80004000, 4096).unwrap();
    memory.write32(0x80004000, 0xdeadbeef).unwrap();
    assert_eq!(memory.read_physical32(0x4000), Ok(0xdeadbeef));
    assert_eq!(
        memory.read32(0x4000),
        Err(MemoryError::Unmapped { address: 0x4000 })
    );
    assert_eq!(
        memory.physical_address(0x4000),
        Err(MemoryError::Unmapped { address: 0x4000 })
    );
    memory.map_virtual_zeroed(0x4000, 4096).unwrap();
    assert_eq!(memory.read32(0x4000), Ok(0));
    memory.write32(0x4000, 0x12345678).unwrap();
    assert_eq!(memory.read32(0x80004000), Ok(0xdeadbeef));
    assert_ne!(memory.physical_address(0x4000).unwrap(), 0x4000);
}

#[test]
fn virtual_allocator_skips_existing_physical_reservations() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x80100000, 4096).unwrap();
    memory.write32(0x80100000, 0xdeadbeef).unwrap();
    memory.map_virtual_zeroed(0x10000, 4096).unwrap();
    assert_eq!(memory.physical_address(0x10000), Ok(0x101000));
    assert_eq!(memory.read32(0x10000), Ok(0));
    assert_eq!(memory.read32(0x80100000), Ok(0xdeadbeef));
    assert_eq!(memory.mapped_bytes(), 8192);
}

#[test]
fn overlapping_virtual_mapping_keeps_backing_and_existing_bytes() {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(0x10000, 1).unwrap();
    let physical = memory.physical_address(0x10000).unwrap();
    memory.write32(0x10000, 0x12345678).unwrap();
    memory.map_virtual_zeroed(0x10001, 4096).unwrap();
    assert_eq!(memory.physical_address(0x10000), Ok(physical));
    assert_eq!(memory.read32(0x10000), Ok(0x12345678));
    assert_eq!(memory.read32(0x11000), Ok(0));
    assert_eq!(memory.mapped_bytes(), 8192);
    memory.map_virtual_zeroed(0x10000, 8192).unwrap();
    assert_eq!(memory.mapped_bytes(), 8192);
}

#[test]
fn identity_collision_is_rejected_before_any_page_or_mapping_changes() {
    let mut memory = Memory::new();
    memory.map_virtual_zeroed(0x12000, 4096).unwrap();
    memory.write32(0x12000, 0x12345678).unwrap();
    let before = memory.mapped_bytes();
    assert_eq!(
        memory.map_zeroed(0x11000, 8192),
        Err(MemoryError::AddressConflict { address: 0x12000 })
    );
    assert_eq!(memory.mapped_bytes(), before);
    assert_eq!(memory.read32(0x12000), Ok(0x12345678));
    assert!(memory.read32(0x11000).is_err());
    assert!(memory.read_physical32(0x11000).is_err());
}

#[test]
fn failed_virtual_pool_allocation_leaves_no_partial_backing() {
    let mut memory = Memory::new();
    // 64 MiB of user pages cannot fit a physical pool that reserves its first
    // MiB for kernel/bootstrap data. Reject the whole plan before allocation.
    assert_eq!(
        memory.map_virtual_zeroed(0, 64 * 1024 * 1024),
        Err(MemoryError::LimitExceeded)
    );
    assert_eq!(memory.mapped_bytes(), 0);
    assert!(memory.read32(0).is_err());
    assert!(memory.read_physical32(1024 * 1024).is_err());
}

#[test]
fn virtual_cross_page_values_follow_noncontiguous_physical_backing() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x80101000, 4096).unwrap();
    memory.write32(0x80101000, 0xcafebabe).unwrap();
    memory.map_virtual_zeroed(0x10000, 8192).unwrap();
    assert_eq!(memory.physical_address(0x10000), Ok(0x100000));
    assert_eq!(memory.physical_address(0x11000), Ok(0x102000));
    memory.write32(0x10ffe, 0x12345678).unwrap();
    assert_eq!(memory.read32(0x10ffe), Ok(0x12345678));
    assert_eq!(memory.read_physical32(0x100ffc), Ok(0x56780000));
    assert_eq!(memory.read_physical32(0x102000), Ok(0x00001234));
    assert_eq!(memory.read32(0x80101000), Ok(0xcafebabe));
}

#[test]
fn synthetic_kpcr_is_cpu_mapped_but_has_no_fabricated_physical_address() {
    let mut memory = Memory::new();
    memory.map_zeroed(0xffdff000, 4096).unwrap();
    memory.write32(0xffdff000, 0x12345678).unwrap();
    assert_eq!(memory.read32(0xffdff000), Ok(0x12345678));
    assert!(matches!(
        memory.physical_address(0xffdff000),
        Err(MemoryError::InvalidMapping { .. })
    ));
    assert!(matches!(
        memory.read_physical32(0x80000000),
        Err(MemoryError::InvalidMapping { .. })
    ));
}

#[test]
fn gpu_dma_bypasses_conflicting_low_user_virtual_translation() {
    let mut memory = dma_memory(&[0x40000, 0xa097]);
    memory.map_virtual_zeroed(0x1000, 4096).unwrap();
    memory.write32(0x1000, 0x80000000).unwrap(); // Invalid header in user VA.
    assert_eq!(memory.read32(0x1000), Ok(0x80000000));
    assert_eq!(memory.read_physical32(0x1000), Ok(0x40000));
    let result = memory.process_nv2a(16).unwrap();
    assert_eq!(result.status, DmaStatus::Idle);
    assert_eq!(
        (result.commands.len(), result.commands[0].parameter),
        (1, 0xa097)
    );
}

#[test]
fn warm_ram_access_tracks_protection_aliases_and_decommit() {
    use xbox::memory::UserProtection::*;
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 4096).unwrap();
    memory.write32(0x1001, 0x1234_abcd).unwrap();
    assert_eq!(memory.read32(0x1001), Ok(0x1234_abcd));
    memory.protect_user_pages(0x1000, 4096, ReadOnly).unwrap();
    assert_eq!(memory.read16(0x1001), Ok(0xabcd));
    assert!(memory.write8(0x1001, 0).is_err());
    assert!(memory.write16(0x1001, 0).is_err());
    assert!(memory.write32(0x1001, 0).is_err());
    memory.write16(0x8000_1001, 0x7654).unwrap();
    assert_eq!(memory.read32(0x1001), Ok(0x1234_7654));
    memory.protect_user_pages(0x1000, 4096, NoAccess).unwrap();
    assert!(memory.read8(0x1001).is_err());
    assert!(memory.read16(0x1001).is_err());
    assert!(memory.read32(0x1001).is_err());

    memory.commit_user_pages(0x10000, 4096, ReadWrite).unwrap();
    memory.write32(0x10000, u32::MAX).unwrap();
    assert_eq!(memory.read32(0x10000), Ok(u32::MAX));
    memory.decommit_user_pages(0x10000, 4096).unwrap();
    assert!(memory.read32(0x10000).is_err());
    assert!(memory.write32(0x10000, 1).is_err());
    memory.commit_user_pages(0x10000, 4096, ReadWrite).unwrap();
    assert_eq!(memory.read32(0x10000), Ok(0));
}
