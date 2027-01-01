//! Independent bitvectors and real EE instructions for data cache diagnostics,
//! enabled fills/stores, aliases and DMA visibility. No cycle-exact claims.
use ps2::{
    Cpu, CpuError, Memory, StepOutcome,
    cache::{CacheError, DataCache, Policy},
    cop0::{Cop0, TlbEntry, TranslationFault},
};

const CODE: u32 = 0x1000;
const DATA: u32 = 0x4000;
const WB: Policy = Policy::WriteBackAllocate;
fn instruction(op: u32, rs: u32, rt: u32, offset: i16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(offset as u16)
}
fn execute(cpu: &mut Cpu, memory: &mut Memory, word: u32) -> Result<StepOutcome, CpuError> {
    memory.write_u32(CODE, word).unwrap();
    cpu.jump(if cpu.system_mode() {
        0x80000000 | CODE
    } else {
        CODE
    });
    cpu.step(memory)
}
fn maintenance(cpu: &mut Cpu, memory: &mut Memory, op: u32, address: u32) {
    cpu.r[8] = u128::from(address);
    assert_eq!(
        execute(cpu, memory, instruction(47, 8, op, 0)),
        Ok(StepOutcome::Executed)
    );
}
fn cache_tag(cache: &mut DataCache, memory: &mut Memory, address: u32) -> u32 {
    cache
        .execute(0x10, address, None, 0, memory)
        .unwrap()
        .taglo
        .unwrap()
}
fn set_tag(cache: &mut DataCache, memory: &mut Memory, address: u32, tag: u32) {
    cache.execute(0x12, address, None, tag, memory).unwrap();
}
fn enabled() -> Cpu {
    let mut cpu = Cpu::new(CODE);
    cpu.cop0.r[16] |= 0x10003;
    cpu
}

#[test]
fn every_index_way_and_word_round_trips_real_nonzero_tags_and_data() {
    let mut memory = Memory::new();
    let mut cache = DataCache::new();
    for index in 0..64u32 {
        for way in 0..2u32 {
            let select = (index * 64) | way;
            let tag = (0x100000 + index * 4096 + way * 0x80000) | 0x78;
            set_tag(&mut cache, &mut memory, select, tag);
            for word in 0..16u32 {
                cache
                    .execute(
                        0x13,
                        select + word * 4,
                        None,
                        0xa5000000 | index << 9 | way << 8 | word,
                        &mut memory,
                    )
                    .unwrap();
            }
        }
    }
    for index in 0..64u32 {
        for way in 0..2u32 {
            let select = (index * 64) | way;
            assert_eq!(
                cache_tag(&mut cache, &mut memory, select),
                (0x100000 + index * 4096 + way * 0x80000) | 0x78
            );
            for word in 0..16u32 {
                assert_eq!(
                    cache
                        .execute(0x11, select + word * 4, None, 0, &mut memory)
                        .unwrap()
                        .taglo,
                    Some(0xa5000000 | index << 9 | way << 8 | word)
                );
            }
        }
    }
    assert_eq!(
        memory.read_u32(0x100000).unwrap(),
        0,
        "diagnostic data writes do not silently write RAM"
    );
}

#[test]
fn tag_load_is_observation_and_index_writeback_uses_pfn_plus_index_for_all64bytes() {
    let mut memory = Memory::new();
    let mut cache = DataCache::new();
    let index = 13u32;
    let selector = (index * 64) | 1;
    let tag = 0x123000 | 0x78;
    set_tag(&mut cache, &mut memory, selector, tag);
    for word in 0..16 {
        cache
            .execute(
                0x13,
                selector + word * 4,
                None,
                0x11220000 | word,
                &mut memory,
            )
            .unwrap();
    }
    let expected: Vec<u8> = (0..16u32)
        .flat_map(|word| (0x11220000 | word).to_le_bytes())
        .collect();
    assert_eq!(cache_tag(&mut cache, &mut memory, selector), tag);
    assert_eq!(memory.read(0x123000 + index * 64, 64).unwrap(), [0; 64]);
    cache.execute(0x14, selector, None, 0, &mut memory).unwrap();
    assert_eq!(memory.read(0x123000 + index * 64, 64).unwrap(), expected);
    assert_eq!(
        cache_tag(&mut cache, &mut memory, selector),
        0x123010,
        "V/D/L cleared, PFN and LRF retained"
    );
    assert_eq!(
        cache
            .execute(0x11, selector + 60, None, 0, &mut memory)
            .unwrap()
            .taglo,
        Some(0x1122000f)
    );
}

#[test]
fn real_guest_index_scan_reads128_distinct_entries_and_does_not_modify_taghi() {
    let mut cpu = Cpu::new(CODE);
    let mut memory = Memory::new();
    let mut words = Vec::new();
    let mut expected = Vec::new();
    cpu.cop0.r[29] = 0xfeedcafe;
    cpu.r[9] = 0xa0008000;
    for index in 0..64u32 {
        for way in 0..2u32 {
            let select = (index * 64) | way;
            let tag = (0x200000 + index * 4096 + way * 0x80000) | 0x30;
            set_tag(&mut cpu.dcache, &mut memory, select, tag);
            expected.push(tag);
            words.extend([
                instruction(9, 0, 8, select as i16),
                instruction(47, 8, 0x10, 0),
                0x4002e000,
                instruction(43, 9, 2, ((index * 2 + way) * 4) as i16),
            ]);
        }
    }
    let code: Vec<_> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    memory.load(CODE, &code).unwrap();
    for _ in &words {
        assert_eq!(cpu.step(&mut memory), Ok(StepOutcome::Executed));
    }
    for (i, tag) in expected.iter().enumerate() {
        assert_eq!(memory.read_u32(0x8000 + i as u32 * 4).unwrap(), *tag);
    }
    assert_eq!(cpu.cop0.r[29], 0xfeedcafe);
    assert_eq!(cpu.cop0.r[9], words.len() as u32);
}

#[test]
fn disabled_bypass_and_enabled_dirty_lines_have_different_real_memory_visibility() {
    let mut memory = Memory::new();
    let mut cpu = Cpu::new(CODE);
    cpu.r[9] = DATA.into();
    cpu.r[2] = 0x11223344;
    execute(&mut cpu, &mut memory, instruction(43, 9, 2, 0)).unwrap();
    assert_eq!(memory.read_u32(DATA).unwrap(), 0x11223344);
    maintenance(&mut cpu, &mut memory, 0x10, 0);
    assert_eq!(cpu.cop0.r[28], 0);
    cpu.cop0.r[16] |= 0x10003;
    cpu.r[2] = 0xaabbccdd;
    execute(&mut cpu, &mut memory, instruction(43, 9, 2, 0)).unwrap();
    assert_eq!(memory.read_u32(DATA).unwrap(), 0x11223344);
    memory.write_u32(DATA, 0x55667788).unwrap(); // A DMA/host write does not snoop.
    execute(&mut cpu, &mut memory, instruction(35, 9, 3, 0)).unwrap();
    assert_eq!(cpu.r[3] as u32, 0xaabbccdd);
    cpu.r[10] = 0xa0000000 | DATA as u128;
    execute(&mut cpu, &mut memory, instruction(35, 10, 4, 0)).unwrap();
    assert_eq!(cpu.r[4] as u32, 0x55667788);
    maintenance(&mut cpu, &mut memory, 0x1c, DATA);
    assert_eq!(memory.read_u32(DATA).unwrap(), 0xaabbccdd);
    maintenance(&mut cpu, &mut memory, 0x10, 0);
    assert_eq!(cpu.cop0.r[28], 0x4030, "clean and valid after writeback");
    memory.write_u32(DATA, 0x76543210).unwrap();
    maintenance(&mut cpu, &mut memory, 0x1a, DATA);
    assert_ne!(cpu.cop0.r[12] & (1 << 18), 0);
    execute(&mut cpu, &mut memory, instruction(35, 9, 3, 0)).unwrap();
    assert_eq!(cpu.r[3] as u32, 0x76543210);
    maintenance(&mut cpu, &mut memory, 0x18, DATA);
    maintenance(&mut cpu, &mut memory, 0x18, DATA);
    assert_eq!(cpu.cop0.r[12] & (1 << 18), 0);
}

#[test]
fn refill_lrf_and_dirty_eviction_follow_actual_conflicting_physical_lines() {
    let mut memory = Memory::new();
    let mut cache = DataCache::new();
    cache
        .write(0x4000, 0x4000, 4, 0x11112222, WB, &mut memory)
        .unwrap();
    assert_eq!(cache_tag(&mut cache, &mut memory, 0), 0x4070);
    cache.read(0x5000, 0x5000, 4, WB, &mut memory).unwrap();
    assert_eq!(cache_tag(&mut cache, &mut memory, 1), 0x5030);
    cache.read(0x4000, 0x4000, 4, WB, &mut memory).unwrap(); // Hits do not change LRF.
    assert_eq!(memory.read_u32(0x4000).unwrap(), 0);
    cache.read(0x6000, 0x6000, 4, WB, &mut memory).unwrap();
    assert_eq!(memory.read_u32(0x4000).unwrap(), 0x11112222);
    assert_eq!(cache_tag(&mut cache, &mut memory, 0), 0x6020);
    assert_eq!(cache_tag(&mut cache, &mut memory, 1), 0x5030);
}

#[test]
fn locked_lines_are_real_local_storage_and_force_refills_into_the_other_way() {
    let mut memory = Memory::new();
    let mut cache = DataCache::new();
    set_tag(&mut cache, &mut memory, 0, 0x4028);
    cache
        .execute(0x13, 0, None, 0x11223344, &mut memory)
        .unwrap();
    cache
        .write(0x4000, 0x4000, 4, 0xaabbccdd, WB, &mut memory)
        .unwrap();
    assert_eq!(
        cache.read(0x4000, 0x4000, 4, WB, &mut memory).unwrap(),
        0xaabbccdd
    );
    assert_eq!(
        cache_tag(&mut cache, &mut memory, 0),
        0x4028,
        "locked stores do not set D"
    );
    assert_eq!(memory.read_u32(DATA).unwrap(), 0);
    cache.read(0x5000, 0x5000, 4, WB, &mut memory).unwrap();
    assert_eq!(cache_tag(&mut cache, &mut memory, 1), 0x5030);
    set_tag(&mut cache, &mut memory, 1, 0x5028);
    let before = cache.clone();
    assert_eq!(
        cache.read(0x6000, 0x6000, 4, WB, &mut memory),
        Err(CacheError::BothWaysLocked { index: 0 })
    );
    assert_eq!(cache, before);
}

#[test]
fn scalar_quadword_fpu_and_vu_accesses_share_the_same_enabled_cache_bytes() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    cpu.r[9] = DATA.into();
    for (store, load, width, offset, value) in [
        (40, 36, 1, 0, 0xabu128),
        (41, 37, 2, 2, 0xcdef),
        (43, 39, 4, 4, 0x89abcdef),
        (63, 55, 8, 8, 0x1122334455667788),
        (31, 30, 16, 16, 0xffeeddccbbaa99887766554433221100),
    ] {
        cpu.r[2] = value;
        execute(&mut cpu, &mut memory, instruction(store, 9, 2, offset)).unwrap();
        execute(&mut cpu, &mut memory, instruction(load, 9, 3, offset)).unwrap();
        assert_eq!(
            cpu.r[3]
                & if width == 16 {
                    u128::MAX
                } else {
                    (1u128 << (width * 8)) - 1
                },
            value
        );
    }
    cpu.fpu.r[4] = 0xdeadbeef;
    execute(&mut cpu, &mut memory, instruction(57, 9, 4, 32)).unwrap();
    execute(&mut cpu, &mut memory, instruction(49, 9, 5, 32)).unwrap();
    assert_eq!(cpu.fpu.r[5], 0xdeadbeef);
    let vector = 0x0123456789abcdef_fedcba9876543210u128;
    cpu.r[2] = vector;
    execute(&mut cpu, &mut memory, instruction(31, 9, 2, 48)).unwrap();
    execute(&mut cpu, &mut memory, instruction(54, 9, 6, 48)).unwrap();
    assert_eq!(memory.vu[0].vector(6), vector);
    execute(&mut cpu, &mut memory, instruction(62, 9, 6, 64)).unwrap();
    assert_eq!(memory.read_u128(DATA + 48).unwrap(), 0);
    assert_eq!(memory.read_u128(DATA + 64).unwrap(), 0);
    maintenance(&mut cpu, &mut memory, 0x1c, DATA);
    maintenance(&mut cpu, &mut memory, 0x1c, DATA + 64);
    assert_eq!(memory.read_u128(DATA + 64).unwrap(), vector);
}

#[test]
fn write_through_no_allocate_and_partial_stores_have_real_hit_and_miss_effects() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    cpu.cop0.r[16] &= !7;
    cpu.r[9] = 0x80000000 | DATA as u128;
    cpu.r[2] = 0xaabbccddeeff0011;
    memory.write_u64(DATA, 0x1122334455667788).unwrap();
    execute(&mut cpu, &mut memory, instruction(42, 9, 2, 1)).unwrap();
    assert_eq!(memory.read_u32(DATA).unwrap(), 0x5566eeff);
    maintenance(&mut cpu, &mut memory, 0x10, 0);
    assert_eq!(cpu.cop0.r[28], 0);
    maintenance(&mut cpu, &mut memory, 0x10, 1);
    assert_eq!(cpu.cop0.r[28], 0);
    execute(&mut cpu, &mut memory, instruction(46, 9, 2, 2)).unwrap();
    assert_eq!(memory.read_u32(DATA).unwrap(), 0x0011eeff);
    execute(&mut cpu, &mut memory, instruction(35, 9, 3, 0)).unwrap();
    cpu.r[2] = 0x76543210;
    execute(&mut cpu, &mut memory, instruction(43, 9, 2, 0)).unwrap();
    assert_eq!(memory.read_u32(DATA).unwrap(), 0x76543210);
    maintenance(&mut cpu, &mut memory, 0x10, 0);
    assert_eq!(cpu.cop0.r[28], 0x4030);
}

#[test]
fn doubleword_merge_instructions_read_and_update_the_cached_bytes_without_snooping() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    cpu.r[9] = DATA.into();
    cpu.r[2] = 0xaabb_ccdd_eeff_0011;
    memory.write_u64(DATA, 0x1122_3344_5566_7788).unwrap();
    execute(&mut cpu, &mut memory, instruction(44, 9, 2, 1)).unwrap();
    execute(&mut cpu, &mut memory, instruction(45, 9, 2, 6)).unwrap();
    assert_eq!(memory.read_u64(DATA).unwrap(), 0x1122_3344_5566_7788);
    memory.write_u64(DATA, u64::MAX).unwrap();
    cpu.r[3] = 0xaabb_ccdd_eeff_0011;
    execute(&mut cpu, &mut memory, instruction(26, 9, 3, 5)).unwrap();
    assert_eq!(cpu.r[3] as u64, 0x3344_5566_aabb_0011);
    cpu.r[3] = 0xaabb_ccdd_eeff_0011;
    execute(&mut cpu, &mut memory, instruction(27, 9, 3, 2)).unwrap();
    assert_eq!(cpu.r[3] as u64, 0xaabb_0011_3344_5566);
    maintenance(&mut cpu, &mut memory, 0x1c, DATA);
    assert_eq!(memory.read_u64(DATA).unwrap(), 0x0011_3344_5566_aabb);
}

#[test]
fn invalid_writeback_and_unsupported_diagnostics_leave_stored_tags_and_data_intact() {
    let mut memory = Memory::new();
    let mut cache = DataCache::new();
    set_tag(&mut cache, &mut memory, 0, 0xffff_f078);
    cache
        .execute(0x13, 0, None, 0x1234_5678, &mut memory)
        .unwrap();
    let before = cache.clone();
    assert_eq!(
        cache.execute(0x14, 0, None, 0, &mut memory),
        Err(CacheError::UnsupportedBacking {
            address: 0xffff_f000
        })
    );
    assert_eq!(cache, before);
    assert_eq!(
        cache.execute(0x0e, 0, None, 0, &mut memory),
        Err(CacheError::UnsupportedOperation(0x0e))
    );
    assert_eq!(cache, before);
    set_tag(&mut cache, &mut memory, 1, 0x4000 | 0x40);
    assert_eq!(
        cache_tag(&mut cache, &mut memory, 1),
        0x4000,
        "invalid cannot remain dirty"
    );
}

#[test]
fn cached_packets_reach_real_gif_dma_only_after_explicit_writeback() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    cpu.r[9] = DATA.into();
    let packet = [
        1 | (1 << 15) | (1u128 << 60) | (14u128 << 64),
        0xffffffffcafebabe | (0x62u128 << 64),
    ];
    for (i, word) in packet.into_iter().enumerate() {
        cpu.r[2] = word;
        execute(
            &mut cpu,
            &mut memory,
            instruction(31, 9, 2, (i * 16) as i16),
        )
        .unwrap();
    }
    memory.write_u32(0x1000e000, 1).unwrap();
    for expected in [0, 0xcafebabe] {
        memory.write_u32(0x1000a010, DATA).unwrap();
        memory.write_u32(0x1000a020, 2).unwrap();
        memory.write_u32(0x1000a000, 0x101).unwrap();
        assert_eq!(memory.read_u64(0x12001080).unwrap() >> 32, expected);
        assert_eq!(memory.hardware.dma[2].chcr & 0x100, 0);
        if expected == 0 {
            maintenance(&mut cpu, &mut memory, 0x1c, DATA);
            assert_eq!(memory.read_u128(DATA).unwrap(), packet[0]);
        }
    }
}

#[test]
fn unsupported_backing_alignment_and_translation_faults_preserve_cpu_and_cache() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    cpu.r[9] = 0x90000000;
    let word = instruction(35, 9, 2, 0);
    memory.write_u32(CODE, word).unwrap();
    let before = cpu.clone();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Cache {
            error: CacheError::UnsupportedBacking {
                address: 0x10000000
            },
            ..
        })
    ));
    assert_eq!(cpu, before);
    cpu.r[9] = 0x80004001;
    cpu.jump(CODE);
    let before = cpu.clone();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory(ps2::memory::MemoryError::Unaligned { .. }))
    ));
    assert_eq!(cpu, before);
    cpu.set_system_mode(true);
    cpu.r[9] = 0x00400000;
    cpu.cop0.r[12] = 0;
    cpu.jump(0x80001000);
    let before = cpu.clone();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Translation {
            fault: TranslationFault::Miss,
            ..
        })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn cache_mode_obeys_asid_global_large_page_odd_invalid_and_scratchpad_rules() {
    let mut c = Cop0::default();
    c.r[12] = 0;
    c.r[16] = 0x10003;
    assert_eq!(c.cache_mode(0x80001000), Some(3));
    assert_eq!(c.cache_mode(0xa0001000), Some(2));
    c.r[10] = 7;
    c.tlb[0] = TlbEntry {
        entry_hi: 0x00400007,
        entry_lo: [0xde, 0x13e],
        page_mask: 0,
    };
    assert_eq!(c.cache_mode(0x00400000), Some(3));
    assert_eq!(c.cache_mode(0x00401000), Some(7));
    c.r[10] = 8;
    assert_eq!(c.cache_mode(0x00400000), None);
    c.tlb[0].entry_lo[0] |= 1;
    c.tlb[0].entry_lo[1] |= 1;
    assert_eq!(c.cache_mode(0x00400000), Some(3));
    c.tlb[0].entry_lo[0] &= !2;
    assert_eq!(c.cache_mode(0x00400000), None);
    c.tlb[0] = TlbEntry {
        entry_hi: 0x00800000,
        entry_lo: [0xdf, 0x117],
        page_mask: 0x6000,
    };
    assert_eq!(c.cache_mode(0x00803000), Some(3));
    assert_eq!(c.cache_mode(0x00804000), Some(2));
    c.tlb[0] = TlbEntry {
        entry_hi: 0x01000000,
        entry_lo: [0x8000001f, 0x1f],
        page_mask: 0,
    };
    assert_eq!(c.cache_mode(0x01003fff), Some(2));
    assert_eq!(c.cache_mode(0x01004000), None);
    c.r[12] = ps2::cop0::ERL;
    assert_eq!(c.cache_mode(0x00123456), Some(2));
    c.r[12] = 0x10;
    assert_eq!(c.cache_mode(0x80001000), None);
}

#[test]
fn guest_access_preflights_a_complete_translated_buffer_before_outputs_or_cache_changes() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    cpu.set_system_mode(true);
    cpu.cop0.r[12] = 0;
    cpu.cop0.tlb[0] = TlbEntry {
        entry_hi: 0x00400000,
        entry_lo: [(4 << 6) | 0x1e, 0], // cached RW even page, invalid odd page
        page_mask: 0,
    };
    memory.load(0x4ff0, &[0x5a; 16]).unwrap();
    let before = cpu.clone();
    assert!(matches!(
        cpu.write_guest(&mut memory, 0x00400ff0, &[0xa5; 32]),
        Err(CpuError::Translation {
            address: 0x00401000,
            write: true,
            fault: TranslationFault::Invalid
        })
    ));
    assert_eq!(cpu, before);
    assert_eq!(memory.read(0x4ff0, 16).unwrap(), [0x5a; 16]);
    cpu.cop0.tlb[0].entry_lo[1] = (5 << 6) | 0x1a; // valid, not writable
    let before = cpu.clone();
    assert!(matches!(
        cpu.write_guest(&mut memory, 0x00400ff0, &[0xa5; 32]),
        Err(CpuError::Translation {
            address: 0x00401000,
            write: true,
            fault: TranslationFault::Modified
        })
    ));
    assert_eq!(cpu, before);
    cpu.cop0.tlb[0].entry_lo[1] |= 4;
    let before_pc = cpu.pc;
    let before_count = cpu.cop0.r[9];
    cpu.write_guest(&mut memory, 0x00400ff0, &[0xa5; 32])
        .unwrap();
    assert_eq!(
        cpu.read_guest(&mut memory, 0x00400ff0, 32).unwrap(),
        [0xa5; 32]
    );
    assert_eq!(
        memory.read(0x4ff0, 32).unwrap(),
        [&[0x5a; 16][..], &[0; 16][..]].concat()
    );
    assert_eq!((cpu.pc, cpu.cop0.r[9]), (before_pc, before_count));
}

#[test]
fn whole_bank_flush_preflights_dirty_writebacks_and_never_partially_commits_an_invalid_tag() {
    let mut memory = Memory::new();
    let mut cache = DataCache::new();
    cache
        .write(0x4000, 0x4000, 4, 0x11223344, WB, &mut memory)
        .unwrap();
    // Later set has an explicitly impossible RAM backing, installed through
    // diagnostics; it must not make an earlier valid dirty line leak to RAM.
    set_tag(&mut cache, &mut memory, 63 * 64, 0x10000060);
    let before = cache.clone();
    assert_eq!(
        cache.flush(&mut memory, true),
        Err(CacheError::UnsupportedBacking {
            address: 0x10000fc0
        })
    );
    assert_eq!(cache, before);
    assert_eq!(memory.read_u32(0x4000).unwrap(), 0);
    cache.flush(&mut memory, false).unwrap();
    assert_eq!(cache_tag(&mut cache, &mut memory, 0) & 0x68, 0);
    assert_eq!(cache_tag(&mut cache, &mut memory, 63 * 64) & 0x68, 0);
    assert_eq!(memory.read_u32(0x4000).unwrap(), 0);
}

#[test]
fn guest_preflight_simulates_later_evictions_and_write_through_misses_without_mutation() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    // A legal first line must not be modified if a later line needs two locked ways.
    set_tag(&mut cpu.dcache, &mut memory, 64, 0x8028);
    set_tag(&mut cpu.dcache, &mut memory, 65, 0x9028);
    let before = cpu.clone();
    assert!(matches!(
        cpu.write_guest(&mut memory, 0x80004030, &[0xff; 32]),
        Err(CpuError::Cache {
            error: CacheError::BothWaysLocked { index: 1 },
            ..
        })
    ));
    assert_eq!(cpu, before);
    assert_eq!(memory.read(0x4030, 32).unwrap(), [0; 32]);
    // K0=0 store miss has no allocation and therefore does not need a free way.
    cpu.cop0.r[16] &= !7;
    cpu.write_guest(&mut memory, 0x80004040, &[0x73; 16])
        .unwrap();
    assert_eq!(memory.read(0x4040, 16).unwrap(), [0x73; 16]);
    assert_eq!(cpu.dcache, before.dcache);
}

#[test]
fn sif_hle_reads_translated_dirty_descriptors_and_inline_prefix_but_live_dma_ref_stays_raw() {
    use ps2::{Executable, elf::LoadedSegment, kernel::Kernel};
    let mut memory = Memory::new();
    let mut cpu = Cpu::new(CODE);
    let executable = Executable {
        entry: CODE,
        flags: 0,
        gp: None,
        segments: vec![LoadedSegment {
            address: CODE,
            file_size: 4,
            memory_size: 4096,
            flags: 7,
        }],
    };
    let mut kernel = Kernel::boot(&mut cpu, &mut memory, &executable, b"").unwrap();
    cpu.set_system_mode(true);
    cpu.cop0.r[16] |= 0x10003;
    cpu.cop0.tlb[0] = TlbEntry {
        entry_hi: 0x00400000,
        entry_lo: [(0x10 << 6) | 0x1f, (0x11 << 6) | 0x1f],
        page_mask: 0,
    };
    let source = 0x00400000;
    let descriptor = 0x800020c0;
    let pattern: Vec<u32> = (0..32).map(|word| 0xface0000 | word).collect();
    for (offset, value) in pattern.iter().copied().enumerate() {
        cpu.r[9] = u128::from(source + offset as u32 * 4);
        cpu.r[2] = u128::from(value);
        execute(&mut cpu, &mut memory, instruction(43, 9, 2, 0)).unwrap();
    }
    for (offset, value) in [source, 0x1c004000, 128, 0x44].into_iter().enumerate() {
        cpu.r[9] = u128::from(descriptor + offset as u32 * 4);
        cpu.r[2] = u128::from(value);
        execute(&mut cpu, &mut memory, instruction(43, 9, 2, 0)).unwrap();
    }
    assert_eq!(memory.read(0x10000, 128).unwrap(), [0; 128]);
    assert_eq!(memory.read(0x20c0, 16).unwrap(), [0; 16]);
    for round in 0..2 {
        cpu.r[3] = 0x77;
        cpu.r[4] = u128::from(descriptor);
        cpu.r[5] = 1;
        kernel.invoke(&mut cpu, &mut memory).unwrap();
        let id = cpu.r[2];
        assert_ne!(id, 0);
        memory.write_u32(0x1000e000, 1).unwrap();
        cpu.r[3] = 0x76;
        cpu.r[4] = id;
        kernel.invoke(&mut cpu, &mut memory).unwrap();
        assert_eq!(cpu.r[2] as i32, -1);
        let mut words = vec![0; memory.sif.fifo[1].len()];
        memory.sif.fifo[1].read(&mut words).unwrap();
        assert_eq!(&words[..4], &[0xc0004000, 32, 0, 0]);
        assert_eq!(
            &words[4..32],
            &pattern[..28],
            "copied inline prefix sees real dirty CPU bytes"
        );
        assert_eq!(
            &words[32..],
            if round == 0 { &[0; 4] } else { &pattern[28..] },
            "live REF uses translated physical RAM without automatic snooping"
        );
        if round == 0 {
            assert_eq!(memory.read(0x10000, 128).unwrap(), [0; 128]);
            cpu.r[3] = 0x64;
            cpu.r[4] = 0;
            kernel.invoke(&mut cpu, &mut memory).unwrap();
            assert_eq!(memory.read_u32(0x10000).unwrap(), pattern[0]);
        }
    }
}

#[test]
fn enabled_self_modifying_code_changes_instruction_memory_only_after_real_writeback() {
    let mut memory = Memory::new();
    let mut cpu = enabled();
    let target = 0x3000;
    memory.write_u32(target, instruction(9, 0, 2, 1)).unwrap();
    cpu.r[9] = u128::from(0x80000000 | target);
    cpu.r[2] = u128::from(instruction(9, 0, 2, 2));
    execute(&mut cpu, &mut memory, instruction(43, 9, 2, 0)).unwrap();
    cpu.jump(target);
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        cpu.r[2], 1,
        "instruction fetch observes RAM, without snooping dirty D-cache"
    );
    maintenance(&mut cpu, &mut memory, 0x1c, target);
    cpu.jump(target);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[2], 2);
}
