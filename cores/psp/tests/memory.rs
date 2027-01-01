use psp::memory::{
    RAM_BASE, RAM_SIZE, SCRATCHPAD_BASE, SCRATCHPAD_SIZE, USER_BASE, USER_END, VRAM_BASE, VRAM_END,
    VRAM_SIZE,
};
use psp::{Memory, MemoryError};

#[test]
fn psp_1000_regions_are_zeroed_and_have_exact_boundaries() {
    let mut memory = Memory::new();
    for (base, size) in [
        (RAM_BASE, RAM_SIZE),
        (SCRATCHPAD_BASE, SCRATCHPAD_SIZE),
        (VRAM_BASE, VRAM_SIZE),
    ] {
        let last = base + size as u32 - 1;
        assert!(
            memory
                .read(base, size)
                .unwrap()
                .iter()
                .all(|&byte| byte == 0)
        );
        memory.write_u8(last, 0x5a).unwrap();
        assert_eq!(memory.read_u8(last).unwrap(), 0x5a);
        if base != VRAM_BASE {
            assert!(memory.read_u8(last + 1).is_err());
            assert!(memory.read(base, size + 1).is_err());
        }
        assert!(memory.read_u8(base - 1).is_err());
    }
    assert_eq!(USER_END, 0x0a00_0000);
    assert_eq!(memory.read_u8(USER_BASE).unwrap(), 0);
}

#[test]
fn ram_and_scratchpad_aliases_share_bytes_in_both_directions() {
    let mut memory = Memory::new();
    for base in [RAM_BASE + 0x3210, SCRATCHPAD_BASE + 0x120] {
        for (index, alias) in [0, 0x4000_0000, 0x8000_0000, 0xc000_0000]
            .into_iter()
            .enumerate()
        {
            let value = 0x1234_0000 | index as u32;
            memory.write_u32(base | alias, value).unwrap();
            for mirror in [0, 0x4000_0000, 0x8000_0000, 0xc000_0000] {
                assert_eq!(memory.read_u32(base | mirror).unwrap(), value);
            }
        }
    }
    memory.write_u16(VRAM_BASE | 0x4000_0000, 0xabcd).unwrap();
    assert_eq!(memory.read_u16(VRAM_BASE).unwrap(), 0xabcd);
}

#[test]
fn integer_accesses_are_little_endian_and_require_natural_alignment() {
    let mut memory = Memory::new();
    memory.write_u32(USER_BASE, 0x89ab_cdef).unwrap();
    assert_eq!(
        memory.read(USER_BASE, 4).unwrap(),
        &[0xef, 0xcd, 0xab, 0x89]
    );
    assert_eq!(memory.read_u16(USER_BASE + 2).unwrap(), 0x89ab);
    memory.write_u16(USER_BASE + 2, 0x4321).unwrap();
    assert_eq!(memory.read_u32(USER_BASE).unwrap(), 0x4321_cdef);

    assert_eq!(
        memory.read_u16(USER_BASE + 1),
        Err(MemoryError::Unaligned {
            address: USER_BASE + 1,
            alignment: 2
        })
    );
    assert_eq!(
        memory.write_u32(USER_BASE + 2, 0),
        Err(MemoryError::Unaligned {
            address: USER_BASE + 2,
            alignment: 4
        })
    );
    assert_eq!(memory.read_u32(USER_BASE).unwrap(), 0x4321_cdef);

    // Host program loading deliberately accepts byte-aligned payloads.
    memory.load(USER_BASE + 1, &[0x11, 0x22]).unwrap();
    assert_eq!(memory.read_u32(USER_BASE).unwrap(), 0x4322_11ef);
}

#[test]
fn invalid_bulk_operations_do_not_partially_modify_memory() {
    let mut memory = Memory::new();
    let tail = USER_END - 4;
    memory.load(tail, &[1, 2, 3, 4]).unwrap();
    assert!(memory.load(tail + 2, &[9, 9, 9]).is_err());
    assert!(memory.fill(tail + 1, 4, 0xff).is_err());
    assert_eq!(memory.read(tail, 4).unwrap(), &[1, 2, 3, 4]);

    // Range arithmetic must remain safe for hostile loader lengths, including
    // a length too large to add to a host pointer or 32-bit guest address.
    for (address, len) in [(USER_BASE, usize::MAX), (0xffff_fffc, 8), (USER_END, 1)] {
        assert!(memory.check_range(address, len).is_err());
        assert!(memory.read(address, len).is_err());
        assert!(memory.fill(address, len, 0).is_err());
    }
    assert_eq!(memory.read(tail, 4).unwrap(), &[1, 2, 3, 4]);
}

#[test]
fn missing_memory_and_unimplemented_devices_fault() {
    let memory = Memory::new();
    for address in [
        0,
        0x4000_0000,
        VRAM_END,
        0x8400_0000, // VRAM does not have the RAM kernel aliases.
        0x1c00_0000,
        0xbc00_0000,
        0xbfc0_0000, // Firmware ROM is not present.
        0x1800_0000, // Must not alias RAM by dropping extra address bits.
    ] {
        assert_eq!(
            memory.read_u32(address),
            Err(MemoryError::Unmapped { address, len: 4 })
        );
    }
}

#[test]
fn split_row_writes_a_row_beside_an_open_read() {
    let mut memory = Memory::new();
    memory.load(RAM_BASE + 0x40, &[7, 8, 9]).unwrap();
    memory.write_u32(VRAM_BASE + 64, 0x0102_0304).unwrap();
    // A frame row in VRAM and the texel row it samples in RAM: two stores, one borrow pair.
    let generation = memory.write_generation();
    let (row, texels) = memory
        .split_row(VRAM_BASE + 64, 4, RAM_BASE + 0x40, 3)
        .unwrap();
    assert_eq!(texels, [7, 8, 9]);
    row.copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    assert_eq!(memory.read_u32(VRAM_BASE + 64).unwrap(), 0xefbe_adde);
    assert_eq!(memory.write_generation(), generation + 1);
    // One store, disjoint: a row and the texel row beginning where it ends.
    let (row, texels) = memory
        .split_row(VRAM_BASE + 128, 8, VRAM_BASE + 136, 8)
        .unwrap();
    row.fill(0x5a);
    assert!(texels.iter().all(|&byte| byte == 0));
    assert_eq!(memory.read_u32(VRAM_BASE + 128).unwrap(), 0x5a5a_5a5a);
    assert_eq!(memory.read_u32(VRAM_BASE + 136).unwrap(), 0);
    // A row sampling what it draws stays the copy path's question, and a refused write
    // books nothing: neither the pages nor the generation moved.
    let generation = memory.write_generation();
    assert!(memory.split_row(VRAM_BASE + 128, 8, VRAM_BASE + 132, 4).is_none());
    assert!(memory.split_row(VRAM_BASE + 128, 8, VRAM_BASE + 124, 8).is_none());
    assert_eq!(memory.write_generation(), generation);
    // And what is not plainly mapped is not split: neither the translated view nor the scratchpad.
    assert!(memory
        .split_row(VRAM_BASE | 0x8000_0000, 4, RAM_BASE + 0x40, 3)
        .is_none());
    assert!(memory
        .split_row(SCRATCHPAD_BASE, 4, RAM_BASE + 0x40, 3)
        .is_none());
    // A plain row is the same write with nothing read beside it: it writes, books the
    // generation, and refuses exactly what the split refuses beside it.
    let generation = memory.write_generation();
    memory.plain_row(VRAM_BASE + 192, 8).unwrap().fill(0x3c);
    assert_eq!(memory.read_u32(VRAM_BASE + 192).unwrap(), 0x3c3c_3c3c);
    assert_eq!(memory.write_generation(), generation + 1);
    assert!(memory.plain_row(VRAM_BASE | 0x8000_0000, 4).is_none());
    assert!(memory.plain_row(SCRATCHPAD_BASE, 4).is_none());
    assert_eq!(memory.write_generation(), generation + 1);
}

#[test]
fn edram_width_validation_returns_previous_width_and_changes_no_bytes() {
    let mut memory = Memory::new();
    memory.write_u32(VRAM_BASE + 0x4040, 0x1234_5678).unwrap();
    assert_eq!(memory.edram_translation_width(), 1024);
    for (width, previous) in [(2048, 1024), (4096, 2048), (512, 4096), (0, 512), (1024, 0)] {
        assert_eq!(memory.set_edram_translation_width(width), Some(previous));
        assert_eq!(memory.edram_translation_width(), width);
        assert_eq!(memory.read_u32(VRAM_BASE + 0x4040).unwrap(), 0x1234_5678);
    }
    let generation = memory.write_generation();
    for width in [1, 511, 513, 1536, 8192, u32::MAX] {
        assert_eq!(memory.set_edram_translation_width(width), None);
        assert_eq!(memory.edram_translation_width(), 1024);
        assert_eq!(memory.write_generation(), generation);
    }
}

#[test]
fn depth_mirrors_match_measured_address_permutations_at_each_width() {
    // Independent byte-offset vectors from the hardware layout: mirror 042
    // is the 16-bit color layout; mirror 046 is the 32-bit color layout.
    let cases = [
        (0, 0x000, 0x600, 0x600),
        (0, 0x200, 0x400, 0x200),
        (0, 0x400, 0x200, 0x400),
        (0, 0x600, 0x000, 0x000),
        (512, 0x000, 0x1040, 0x1040),
        (512, 0x020, 0x1060, 0x1000),
        (512, 0x100, 0x1140, 0x1060),
        (1024, 0x000, 0x2040, 0x2040),
        (1024, 0x020, 0x2060, 0x2000),
        (1024, 0x200, 0x2240, 0x2060),
        (2048, 0x000, 0x4040, 0x4040),
        (2048, 0x020, 0x4060, 0x4000),
        (2048, 0x400, 0x4440, 0x4060),
        (2048, 0x7e0, 0x47a0, 0x47a0),
        (4096, 0x000, 0x8040, 0x8040),
        (4096, 0x020, 0x8060, 0x8000),
        (4096, 0x800, 0x8840, 0x8060),
        (4096, 0xfe0, 0x8fa0, 0x8fa0),
    ];
    let mut memory = Memory::new();
    for (width, logical, physical16, physical32) in cases {
        memory.set_edram_translation_width(width).unwrap();
        for (view, physical) in [(0x0420_0000, physical16), (0x0460_0000, physical32)] {
            for high in [0, 0x10_0000, 0x1e_0000] {
                memory.fill(VRAM_BASE, VRAM_SIZE, 0).unwrap();
                let value = 0xa1b2_c3d4;
                memory.write_u32(view + high + logical, value).unwrap();
                assert_eq!(memory.read_u32(VRAM_BASE + high + physical).unwrap(), value);
                assert_eq!(memory.read_u32(view + high + logical).unwrap(), value);
                assert_eq!(memory.read_u16(view + high + logical + 2).unwrap(), 0xa1b2);
                assert_eq!(memory.read_u8(view + high + logical + 3).unwrap(), 0xa1);
                memory
                    .write_u16(VRAM_BASE + high + physical, 0x9876)
                    .unwrap();
                assert_eq!(memory.read_u16(view + high + logical).unwrap(), 0x9876);
            }
        }
    }
}

#[test]
fn every_vram_view_has_cached_uncached_aliases_and_exact_outer_boundaries() {
    let mut memory = Memory::new();
    for view in [0x0400_0000, 0x0420_0000, 0x0440_0000, 0x0460_0000] {
        memory.write_u32(view + 0x1234, 0x0123_4567).unwrap();
        assert_eq!(memory.read_u32(view + 0x4000_1234).unwrap(), 0x0123_4567);
        memory.write_u32(view + 0x4000_1234, 0x89ab_cdef).unwrap();
        assert_eq!(memory.read_u32(view + 0x1234).unwrap(), 0x89ab_cdef);
        let last = view + VRAM_SIZE as u32 - 1;
        memory.write_u8(last, 0x5a).unwrap();
        assert_eq!(memory.read_u8(last).unwrap(), 0x5a);
    }
    memory.write_u32(VRAM_BASE + 0x100, 0x7654_3210).unwrap();
    assert_eq!(memory.read_u32(0x0440_0100).unwrap(), 0x7654_3210);
    assert!(memory.check_range(VRAM_BASE, VRAM_SIZE * 4).is_ok());
    assert!(memory.check_range(VRAM_BASE, VRAM_SIZE * 4 + 1).is_err());
    for address in [VRAM_END, VRAM_END | 0x4000_0000, 0x8400_0000, 0xc400_0000] {
        assert!(memory.read_u8(address).is_err());
    }
}

#[test]
fn copied_reads_and_bulk_writes_cross_noncontiguous_depth_groups() {
    let mut memory = Memory::new();
    memory.set_edram_translation_width(2048).unwrap();
    let view = 0x0460_0000;
    let input: Vec<u8> = (0..4096).map(|i| (i ^ (i >> 5)) as u8).collect();
    let generation = memory.write_generation();
    memory.load(view, &input).unwrap();
    assert_eq!(memory.write_generation(), generation + 1);
    assert_eq!(memory.read_copy(view, input.len()).unwrap(), input);
    assert_eq!(memory.read(view, 32).unwrap(), &input[..32]);
    assert_eq!(
        memory.read(view, 33),
        Err(MemoryError::NonContiguous {
            address: view,
            len: 33
        })
    );
    assert!(memory.check_range(view + 17, 1000).is_ok());
    let mut output = [0; 1000];
    memory.read_into(view + 17, &mut output).unwrap();
    assert_eq!(&output, &input[17..1017]);
    for (logical, physical) in [(0, 0x4040), (32, 0x4000), (64, 0x40c0), (1024, 0x4060)] {
        assert_eq!(
            memory.read(VRAM_BASE + physical, 32).unwrap(),
            &input[logical..logical + 32]
        );
    }
    memory.fill(view + 29, 70, 0x5a).unwrap();
    let output = memory.read_copy(view, 128).unwrap();
    assert_eq!(&output[..29], &input[..29]);
    assert_eq!(&output[29..99], &[0x5a; 70]);
    assert_eq!(&output[99..], &input[99..128]);
}

#[test]
fn invalid_translated_bulk_ranges_are_atomic_and_do_not_allocate_extreme_lengths() {
    let mut memory = Memory::new();
    memory.load(VRAM_END - 4, &[1, 2, 3, 4]).unwrap();
    let generation = memory.write_generation();
    assert!(memory.load(VRAM_END - 4, &[5; 8]).is_err());
    assert!(memory.fill(VRAM_END - 4, 8, 5).is_err());
    assert_eq!(memory.read_copy(VRAM_END - 4, 4).unwrap(), [1, 2, 3, 4]);
    assert_eq!(memory.write_generation(), generation);
    let mut output = [0xa5; 8];
    assert!(memory.read_into(VRAM_END - 4, &mut output).is_err());
    assert_eq!(output, [0xa5; 8]);
    assert!(memory.read_copy(VRAM_BASE, usize::MAX).is_err());
    assert!(memory.read_copy(0xffff_ffff, 2).is_err());
}

#[test]
fn changing_translation_reinterprets_views_without_moving_physical_vram() {
    let mut memory = Memory::new();
    memory.set_edram_translation_width(2048).unwrap();
    memory.write_u32(0x0460_0000, 0x1234_5678).unwrap();
    assert_eq!(memory.read_u32(VRAM_BASE + 0x4040).unwrap(), 0x1234_5678);
    memory.set_edram_translation_width(4096).unwrap();
    assert_eq!(memory.read_u32(0x0460_0000).unwrap(), 0);
    assert_eq!(memory.read_u32(VRAM_BASE + 0x4040).unwrap(), 0x1234_5678);
    memory.set_edram_translation_width(2048).unwrap();
    assert_eq!(memory.read_u32(0x4460_0000).unwrap(), 0x1234_5678);
}

#[test]
fn word_accesses_through_translated_views_match_the_copying_path() {
    let mut memory = Memory::new();
    let pattern: Vec<u8> = (0..VRAM_SIZE).map(|i| (i * 7 + i / 4096) as u8).collect();
    for width in [0, 512, 1024, 2048, 4096] {
        memory.set_edram_translation_width(width).unwrap();
        memory.load(VRAM_BASE, &pattern).unwrap();
        for view in [0x0420_0000u32, 0x0460_0000] {
            for logical in (0..VRAM_SIZE as u32).step_by(4093 * 4) {
                let address = view + logical;
                let copy = |len| memory.read_copy(address, len).unwrap();
                assert_eq!(memory.read_u32(address).unwrap().to_le_bytes().to_vec(), copy(4));
                assert_eq!(memory.read_u16(address + 2).unwrap().to_le_bytes().to_vec(), memory.read_copy(address + 2, 2).unwrap());
                assert_eq!(vec![memory.read_u8(address + 1).unwrap()], memory.read_copy(address + 1, 1).unwrap());
            }
            let address = view + 0x1_2340;
            let generation = memory.write_generation();
            memory.write_u32(address, 0x0bad_f00d).unwrap();
            assert_ne!(memory.write_generation(), generation);
            assert_eq!(memory.read_copy(address, 4).unwrap(), 0x0bad_f00du32.to_le_bytes());
            memory.write_u16(address + 2, 0x1234).unwrap();
            assert_eq!(memory.read_copy(address, 4).unwrap(), [0x0d, 0xf0, 0x34, 0x12]);
        }
    }
}
