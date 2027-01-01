use ps2::iop_heap::{Block, Heap, HeapError, HeapSnapshot};

fn heap() -> Heap {
    Heap::new(0x20000, 0x200000).unwrap()
}

fn assert_partition(snapshot: &HeapSnapshot) {
    let mut blocks: Vec<_> = snapshot
        .allocations
        .iter()
        .chain(&snapshot.free)
        .copied()
        .collect();
    blocks.sort_by_key(|b| b.address);
    let mut end = snapshot.start;
    for block in blocks {
        assert_eq!(block.address, end);
        assert_eq!(block.address & 255, 0);
        assert_eq!(block.size & 255, 0);
        assert_ne!(block.size, 0);
        end = end.checked_add(block.size).unwrap();
        assert!(end <= snapshot.end);
    }
    assert_eq!(end, snapshot.end);
    for pair in snapshot.free.windows(2) {
        assert!(pair[0].address + pair[0].size < pair[1].address);
    }
}

#[test]
fn declared_heap_excludes_reserved_iop_services_and_has_exclusive_end() {
    let h = heap();
    assert_eq!(
        h.snapshot(),
        HeapSnapshot {
            start: 0x20000,
            end: 0x200000,
            allocations: vec![],
            free: vec![Block {
                address: 0x20000,
                size: 0x1e0000
            }],
        }
    );
}

#[test]
fn invalid_or_unaligned_constructor_ranges_are_rejected() {
    for (start, end) in [(0, 0x200000), (0x100, 0x100), (0x200, 0x100)] {
        assert_eq!(
            Heap::new(start, end),
            Err(HeapError::InvalidRange { start, end })
        );
    }
    for (start, end) in [(0x101, 0x200), (0x100, 0x201), (0x1ff, 0x202)] {
        assert_eq!(
            Heap::new(start, end),
            Err(HeapError::UnalignedRange { start, end })
        );
    }
}

#[test]
fn sysmem_rounds_requested_bytes_to_256_and_returns_lowest_suitable_addresses() {
    let mut h = heap();
    let requested = [1, 255, 256, 257, 511, 512, 513];
    let expected = [
        (0x20000, 256),
        (0x20100, 256),
        (0x20200, 256),
        (0x20300, 512),
        (0x20500, 512),
        (0x20700, 512),
        (0x20900, 768),
    ];
    for (size, (address, _)) in requested.into_iter().zip(expected) {
        assert_eq!(h.allocate(size), Some(address));
    }
    assert_eq!(
        h.snapshot().allocations,
        expected.map(|(address, size)| Block { address, size })
    );
    assert_eq!(
        h.snapshot().free,
        vec![Block {
            address: 0x20c00,
            size: 0x1df400
        }]
    );
    assert_partition(&h.snapshot());
}

#[test]
fn zero_overflow_and_oom_requests_preserve_the_complete_state() {
    let mut h = Heap::new(0x100, 0x400).unwrap();
    assert_eq!(h.allocate(1), Some(0x100));
    for size in [0, 513, 0x80000000, 0xffffff01, u32::MAX] {
        let before = h.snapshot();
        assert_eq!(h.allocate(size), None, "size{size}");
        assert_eq!(h.snapshot(), before);
    }
    assert_eq!(h.allocate(512), Some(0x200));
    assert_eq!(h.snapshot().free, vec![]);
    let before = h.snapshot();
    assert_eq!(h.allocate(1), None);
    assert_eq!(h.snapshot(), before);
}

#[test]
fn freeing_requires_the_exact_live_base_including_256_aligned_interior_addresses() {
    let mut h = heap();
    assert_eq!(h.allocate(768), Some(0x20000));
    for address in [
        0,
        0x10000,
        0x20001,
        0x20100,
        0x20200,
        0x20300,
        0x200000,
        u32::MAX,
    ] {
        let before = h.snapshot();
        assert_eq!(h.free(address), -1, "address{address:08x}");
        assert_eq!(h.snapshot(), before);
    }
    assert_eq!(h.free(0x20000), 0);
    let before = h.snapshot();
    assert_eq!(h.free(0x20000), -1);
    assert_eq!(h.snapshot(), before);
    assert_eq!(
        h.snapshot().free,
        vec![Block {
            address: 0x20000,
            size: 0x1e0000
        }]
    );
}

#[test]
fn first_fit_reuses_a_lower_hole_before_extending_a_higher_free_region() {
    let mut h = Heap::new(0x1000, 0x2000).unwrap();
    assert_eq!(h.allocate(256), Some(0x1000));
    assert_eq!(h.allocate(768), Some(0x1100));
    assert_eq!(h.allocate(256), Some(0x1400));
    assert_eq!(h.free(0x1100), 0);
    assert_eq!(h.allocate(512), Some(0x1100));
    assert_eq!(h.allocate(256), Some(0x1300));
    assert_eq!(h.allocate(256), Some(0x1500));
    assert_partition(&h.snapshot());
}

#[test]
fn fragmented_total_free_space_does_not_satisfy_a_larger_contiguous_request() {
    let mut h = Heap::new(0x1000, 0x1400).unwrap();
    for address in [0x1000, 0x1100, 0x1200, 0x1300] {
        assert_eq!(h.allocate(256), Some(address));
    }
    assert_eq!(h.free(0x1000), 0);
    assert_eq!(h.free(0x1200), 0);
    let before = h.snapshot();
    assert_eq!(h.allocate(257), None);
    assert_eq!(h.snapshot(), before);
    assert_eq!(h.free(0x1100), 0);
    assert_eq!(h.allocate(768), Some(0x1000));
    assert_partition(&h.snapshot());
}

#[test]
fn coalesces_both_neighbors_regardless_of_free_order() {
    for order in [
        [0, 2, 1],
        [2, 0, 1],
        [1, 0, 2],
        [1, 2, 0],
        [0, 1, 2],
        [2, 1, 0],
    ] {
        let mut h = Heap::new(0x1000, 0x1300).unwrap();
        let addresses = [
            h.allocate(1).unwrap(),
            h.allocate(1).unwrap(),
            h.allocate(1).unwrap(),
        ];
        for index in order {
            assert_eq!(h.free(addresses[index]), 0);
            assert_partition(&h.snapshot());
        }
        assert_eq!(
            h.snapshot().free,
            vec![Block {
                address: 0x1000,
                size: 768
            }]
        );
        assert_eq!(h.allocate(768), Some(0x1000));
    }
}

#[test]
fn arithmetic_near_the_32_bit_limit_never_wraps_into_low_memory() {
    let mut h = Heap::new(0xfffffc00, 0xffffff00).unwrap();
    assert_eq!(h.allocate(257), Some(0xfffffc00));
    assert_eq!(h.allocate(256), Some(0xfffffe00));
    let before = h.snapshot();
    assert_eq!(h.allocate(u32::MAX), None);
    assert_eq!(h.snapshot(), before);
    assert_eq!(h.free(0xfffffc00), 0);
    assert_eq!(h.free(0xfffffe00), 0);
    assert_eq!(
        h.snapshot().free,
        vec![Block {
            address: 0xfffffc00,
            size: 768
        }]
    );
    assert_partition(&h.snapshot());
}

#[test]
fn repeated_fragmentation_keeps_allocations_disjoint_and_conserves_owned_space() {
    let mut h = Heap::new(0x1000, 0x11000).unwrap();
    let mut live = Vec::new();
    let mut state = 0x12345678u32;
    for _ in 0..4000 {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        if state & 3 == 0 && !live.is_empty() {
            let index = (state as usize >> 8) % live.len();
            let address = live.swap_remove(index);
            assert_eq!(h.free(address), 0);
        } else if let Some(address) = h.allocate((state >> 8) & 2047) {
            assert!(!live.contains(&address));
            live.push(address);
        }
        assert_partition(&h.snapshot());
        assert_eq!(h.snapshot().allocations.len(), live.len());
    }
    for address in live {
        assert_eq!(h.free(address), 0);
    }
    assert_eq!(
        h.snapshot().free,
        vec![Block {
            address: 0x1000,
            size: 0x10000
        }]
    );
}
