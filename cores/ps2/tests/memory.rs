use ps2::memory::{Memory, MemoryError, RAM_SIZE, SCRATCHPAD_BASE, SCRATCHPAD_SIZE};

#[test]
fn all_supported_ram_aliases_share_bytes_and_little_endian_quadwords() {
    let mut memory = Memory::new();
    let aliases = [0, 0x2000_0000, 0x3000_0000, 0x8000_0000, 0xa000_0000];
    let value = 0xffee_ddcc_bbaa_9988_7766_5544_3322_1100_u128;
    for (index, base) in aliases.into_iter().enumerate() {
        memory
            .write_u128(base + 0x10, value + index as u128)
            .unwrap();
        for other in aliases {
            assert_eq!(
                memory.read_u128(other + 0x10).unwrap(),
                value + index as u128
            );
            assert_eq!(
                memory.read(other + 0x10, 16).unwrap(),
                &(value + index as u128).to_le_bytes()
            );
        }
    }
    memory.write_u8(0xa000_001f, 0x42).unwrap();
    assert_eq!(memory.read_u8(0x2000_001f).unwrap(), 0x42);
    memory.write_u16(0x8000_0012, 0x1234).unwrap();
    assert_eq!(memory.read_u16(0x0012).unwrap(), 0x1234);
    memory.write_u32(0x3000_0014, 0xdead_beef).unwrap();
    assert_eq!(memory.read_u32(0xa000_0014).unwrap(), 0xdead_beef);
    memory
        .write_u64(0x2000_0018, 0x0123_4567_89ab_cdef)
        .unwrap();
    assert_eq!(memory.read_u64(0x8000_0018).unwrap(), 0x0123_4567_89ab_cdef);
}

#[test]
fn scratchpad_is_independent_and_rejects_physical_segment_aliases() {
    let mut memory = Memory::new();
    memory.write_u128(SCRATCHPAD_BASE, u128::MAX).unwrap();
    assert_eq!(memory.read_u128(0).unwrap(), 0);
    assert_eq!(memory.read_u128(SCRATCHPAD_BASE).unwrap(), u128::MAX);
    let last = SCRATCHPAD_BASE + SCRATCHPAD_SIZE as u32 - 1;
    memory.write_u8(last, 0x5a).unwrap();
    assert_eq!(memory.read_u8(last).unwrap(), 0x5a);
    for address in [SCRATCHPAD_BASE - 1, last + 1, 0xf000_0000, 0x1000_0000] {
        assert!(matches!(
            memory.read(address, 1),
            Err(MemoryError::Unmapped { .. })
        ));
    }
}

#[test]
fn range_faults_preserve_the_complete_destination_for_load_and_fill() {
    let mut memory = Memory::new();
    for (base, size) in [(0, RAM_SIZE), (SCRATCHPAD_BASE, SCRATCHPAD_SIZE)] {
        let last = base + size as u32 - 16;
        memory.fill(last, 16, 0xa5).unwrap();
        assert!(memory.load(last + 8, &[0x42; 16]).is_err());
        assert_eq!(memory.read(last, 16).unwrap(), &[0xa5; 16]);
        assert!(memory.fill(last + 8, 16, 0x42).is_err());
        assert_eq!(memory.read(last, 16).unwrap(), &[0xa5; 16]);
        assert!(memory.read(last + 8, 16).is_err());
        assert!(memory.check_range(base, usize::MAX).is_err());
        assert!(memory.fill(base, usize::MAX, 0).is_err());
        assert_eq!(memory.read(last, 16).unwrap(), &[0xa5; 16]);
    }
}

#[test]
fn aligned_accessors_reject_misaligned_addresses_before_mutating_memory() {
    let mut memory = Memory::new();
    memory.fill(0x10, 32, 0x6d).unwrap();
    assert_eq!(
        memory.read_u16(0x11),
        Err(MemoryError::Unaligned {
            address: 0x11,
            alignment: 2
        })
    );
    assert_eq!(
        memory.read_u32(0x12),
        Err(MemoryError::Unaligned {
            address: 0x12,
            alignment: 4
        })
    );
    assert_eq!(
        memory.read_u64(0x14),
        Err(MemoryError::Unaligned {
            address: 0x14,
            alignment: 8
        })
    );
    assert_eq!(
        memory.read_u128(0x18),
        Err(MemoryError::Unaligned {
            address: 0x18,
            alignment: 16
        })
    );
    assert!(memory.write_u16(0x11, 0).is_err());
    assert!(memory.write_u32(0x12, 0).is_err());
    assert!(memory.write_u64(0x14, 0).is_err());
    assert!(memory.write_u128(0x18, 0).is_err());
    assert_eq!(memory.read(0x10, 32).unwrap(), &[0x6d; 32]);
    // Arbitrary byte ranges remain legal even when a typed access would fail.
    memory.load(0x11, &[1, 2, 3]).unwrap();
    assert_eq!(memory.read(0x11, 3).unwrap(), &[1, 2, 3]);
}

#[test]
fn unsupported_regions_and_addresses_that_would_wrap_never_alias_ram() {
    let mut memory = Memory::new();
    memory.fill(0, 16, 0x9b).unwrap();
    for address in [
        0x0200_0000,
        0x1000_0000,
        0x1200_0000,
        0x1fc0_0000,
        0x2200_0000,
        0x4000_0000,
        0x8200_0000,
        0x9fc0_0000,
        0xa200_0000,
        0xbfc0_0000,
        0xc000_0000,
        0xffff_fff0,
    ] {
        assert_eq!(
            memory.read(address, 16),
            Err(MemoryError::Unmapped { address, len: 16 })
        );
        assert!(memory.load(address, &[0; 16]).is_err());
        assert!(memory.fill(address, 16, 0).is_err());
    }
    assert!(memory.load(u32::MAX, &[1, 2]).is_err());
    assert!(memory.read(u32::MAX, usize::MAX).is_err());
    assert_eq!(memory.read(0, 16).unwrap(), &[0x9b; 16]);
}

#[test]
fn final_ram_bytes_are_accessible_through_every_alias_without_crossing_regions() {
    let mut memory = Memory::new();
    for base in [0, 0x2000_0000, 0x3000_0000, 0x8000_0000, 0xa000_0000] {
        let last = base + RAM_SIZE as u32 - 16;
        memory.write_u128(last, u128::MAX).unwrap();
        assert_eq!(memory.read_u128(last).unwrap(), u128::MAX);
        assert_eq!(memory.read_u8(last + 15).unwrap(), 0xff);
        assert!(memory.read(last + 15, 2).is_err());
        assert!(memory.write_u8(last + 16, 0).is_err());
    }
}
