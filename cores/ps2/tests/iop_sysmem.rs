use ps2::iop_heap::{
    AllocationMode, Block, DEFAULT_HEAP_START, FREE, HeapError, IOP_RAM_SIZE, SharedSysmem,
};

fn small() -> SharedSysmem {
    SharedSysmem::new(IOP_RAM_SIZE - 0x1000).unwrap()
}

#[test]
fn retiring_a_bios_generation_invalidates_every_old_allocator_handle() {
    let old = SharedSysmem::default();
    let retained = old.clone();
    let address = old.allocate(512).unwrap();
    old.invalidate();
    assert!(!retained.is_active());
    assert_eq!(retained.allocate(256), None);
    assert_eq!(retained.allocate_raw(2, 256, address), None);
    assert_eq!(retained.free(address), -1);
    assert_eq!(retained.query_total_free_mem_size(), 0);
    assert_eq!(retained.query_max_free_mem_size(), 0);
    assert_eq!(retained.query_block_top_address(address), u32::MAX);
    assert_eq!(retained.query_block_size(0), u32::MAX);
    let fresh = SharedSysmem::default();
    assert_eq!(fresh.allocate(512), Some(address));
    assert_eq!(retained.free(address), -1);
    assert_eq!(fresh.query_block_size(address), 512);
}

#[test]
fn native_bios_map_exposes_reserved_used_space_and_one_real_free_extent() {
    let memory = SharedSysmem::default();
    assert_eq!(DEFAULT_HEAP_START, 0x4_0000);
    assert_eq!(memory.query_mem_size(), 0x20_0000);
    for address in [0, 1, DEFAULT_HEAP_START - 1] {
        assert_eq!(memory.query_block_top_address(address), 0);
        assert_eq!(memory.query_block_size(address), DEFAULT_HEAP_START);
        assert_eq!(memory.free(address), -1);
    }
    let free = IOP_RAM_SIZE - DEFAULT_HEAP_START;
    assert_eq!(memory.query_total_free_mem_size(), free);
    assert_eq!(memory.query_max_free_mem_size(), free);
    for address in [DEFAULT_HEAP_START, DEFAULT_HEAP_START + 1, IOP_RAM_SIZE - 1] {
        assert_eq!(
            memory.query_block_top_address(address),
            FREE | DEFAULT_HEAP_START
        );
        assert_eq!(memory.query_block_size(address), FREE | free);
    }
    assert_eq!(memory.query_block_top_address(IOP_RAM_SIZE), u32::MAX);
    assert_eq!(memory.query_block_size(u32::MAX), u32::MAX);
    let before = memory.snapshot();
    assert_eq!(
        memory.allocate_block(AllocationMode::Address(0x100), 256),
        None
    );
    assert_eq!(memory.snapshot(), before);
}

#[test]
fn first_last_and_address_split_real_rounded_extents_and_coalesce_again() {
    let memory = small();
    let first = memory.allocate_block(AllocationMode::First, 257).unwrap();
    let last = memory.allocate_block(AllocationMode::Last, 257).unwrap();
    let middle = memory
        .allocate_block(AllocationMode::Address(0x1ff500), 257)
        .unwrap();
    assert_eq!(
        first,
        Block {
            address: 0x1ff000,
            size: 512
        }
    );
    assert_eq!(
        last,
        Block {
            address: 0x1ffe00,
            size: 512
        }
    );
    assert_eq!(
        middle,
        Block {
            address: 0x1ff500,
            size: 512
        }
    );
    assert_eq!(
        memory.snapshot().free,
        vec![
            Block {
                address: 0x1ff200,
                size: 0x300
            },
            Block {
                address: 0x1ff700,
                size: 0x700
            },
        ]
    );
    assert_eq!(memory.query_total_free_mem_size(), 0xa00);
    assert_eq!(memory.query_max_free_mem_size(), 0x700);
    for block in [middle, first, last] {
        assert_eq!(
            memory.query_block_top_address(block.address + block.size - 1),
            block.address
        );
        assert_eq!(memory.query_block_size(block.address + 1), block.size);
        assert_eq!(memory.free(block.address), 0);
    }
    assert_eq!(
        memory.snapshot().free,
        vec![Block {
            address: 0x1ff000,
            size: 0x1000
        }]
    );
}

#[test]
fn last_chooses_highest_fitting_hole_and_allocates_from_its_high_end() {
    let memory = small();
    memory
        .allocate_block(AllocationMode::Address(0x1ff600), 0x100)
        .unwrap();
    memory
        .allocate_block(AllocationMode::Address(0x1ff800), 0x400)
        .unwrap();
    assert_eq!(
        memory.allocate_block(AllocationMode::Last, 0x500),
        Some(Block {
            address: 0x1ff100,
            size: 0x500
        })
    );
    assert_eq!(memory.allocate(1), Some(0x1ff000));
    assert_eq!(
        memory.allocate_block(AllocationMode::Last, 1),
        Some(Block {
            address: 0x1fff00,
            size: 256
        })
    );
    assert_eq!(memory.query_max_free_mem_size(), 0x300);
    assert_eq!(memory.query_total_free_mem_size(), 0x400);
}

#[test]
fn rpc_stack_and_module_handles_share_one_owner_and_survive_handle_drops() {
    let rpc = small();
    let stacks = rpc.clone();
    let modules = stacks.clone();
    let rpc_address = rpc.allocate(1).unwrap();
    let stack = stacks.allocate_block(AllocationMode::Last, 0x381).unwrap();
    let module = modules.allocate_raw(2, 0x101, 0x1ff400).unwrap();
    assert_eq!(
        stack,
        Block {
            address: 0x1ffc00,
            size: 0x400
        }
    );
    assert_eq!(module.size, 0x200);
    assert_eq!(stacks.query_block_size(rpc_address), 256);
    assert_eq!(rpc.snapshot(), modules.snapshot());
    assert_eq!(rpc.query_total_free_mem_size(), 0x900);
    assert_eq!(rpc.allocate_raw(2, 256, module.address), None);
    assert_eq!(rpc.free(stack.address), 0);
    assert_eq!(stacks.free(stack.address), -1); // Same live ownership, no copy.
    drop(rpc);
    drop(stacks);
    assert_eq!(modules.query_total_free_mem_size(), 0xd00);
    assert_eq!(modules.free(module.address), 0);
    assert_eq!(modules.free(rpc_address), 0);
    assert_eq!(modules.query_total_free_mem_size(), 0x1000);
}

#[test]
fn allocator_queries_and_frees_do_not_mask_cpu_or_ram_mirror_aliases() {
    let memory = SharedSysmem::default();
    let block = memory.allocate_block(AllocationMode::First, 512).unwrap();
    for alias in [
        block.address + 0x200000,
        block.address | 0x8000_0000,
        block.address | 0xa000_0000,
        block.address | 0x1c00_0000,
    ] {
        let before = memory.snapshot();
        assert_eq!(
            memory.allocate_block(AllocationMode::Address(alias), 256),
            None
        );
        assert_eq!(memory.free(alias), -1);
        assert_eq!(memory.query_block_top_address(alias), u32::MAX);
        assert_eq!(memory.query_block_size(alias), u32::MAX);
        assert_eq!(memory.snapshot(), before);
    }
    assert_eq!(memory.free(block.address), 0);
}

#[test]
fn invalid_modes_sizes_ranges_and_overlapping_address_requests_are_atomic() {
    for start in [0, IOP_RAM_SIZE, IOP_RAM_SIZE + 256] {
        assert_eq!(
            SharedSysmem::new(start).unwrap_err(),
            HeapError::InvalidRange {
                start,
                end: IOP_RAM_SIZE
            }
        );
    }
    assert_eq!(
        SharedSysmem::new(0x40001).unwrap_err(),
        HeapError::UnalignedRange {
            start: 0x40001,
            end: IOP_RAM_SIZE
        }
    );
    let memory = small();
    memory
        .allocate_block(AllocationMode::Address(0x1ff400), 512)
        .unwrap();
    for (mode, size, address) in [
        (3, 256, 0),
        (u32::MAX, 256, 0),
        (0, 0, 0),
        (1, u32::MAX, 0),
        (2, 256, 0x1ff401),
        (2, 0x500, 0x1ff000),
        (2, 0x400, 0x1ff500),
        (2, 257, 0x1fff00),
        (2, 256, 0xffff_ff00),
        (2, u32::MAX, 0x1ff000),
    ] {
        let before = memory.snapshot();
        assert_eq!(
            memory.allocate_raw(mode, size, address),
            None,
            "{mode}/{size:x}/{address:x}"
        );
        assert_eq!(memory.snapshot(), before);
    }
    for address in [0x1ff401, 0x1ff500, 0x1ff600, IOP_RAM_SIZE] {
        let before = memory.snapshot();
        assert_eq!(memory.free(address), -1);
        assert_eq!(memory.snapshot(), before);
    }
}

#[test]
fn raw_first_last_ignore_address_and_full_exhaustion_has_zero_free_queries() {
    let memory = small();
    assert_eq!(
        memory.allocate_raw(0, 256, u32::MAX),
        Some(Block {
            address: 0x1ff000,
            size: 256
        })
    );
    assert_eq!(
        memory.allocate_raw(1, 256, u32::MAX),
        Some(Block {
            address: 0x1fff00,
            size: 256
        })
    );
    assert_eq!(
        memory.allocate_raw(2, 0xe00, 0x1ff100),
        Some(Block {
            address: 0x1ff100,
            size: 0xe00
        })
    );
    assert_eq!(memory.query_total_free_mem_size(), 0);
    assert_eq!(memory.query_max_free_mem_size(), 0);
    assert_eq!(memory.allocate(1), None);
    assert_eq!(memory.query_block_size(0x1ff100), 0xe00);
}
