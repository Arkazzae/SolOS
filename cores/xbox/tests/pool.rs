// The kernel's pool: aligned blocks with a POOL_HEADER, whole pages for
// large requests, reuse of freed ranges, sizes, and frees of anything that is
// not a block stopping the run.
use xbox::cpu::{Cpu, EAX, ESP};
use xbox::kernel::Kernel;
use xbox::memory::Memory;
use xbox::pool::{Block, Pool};

#[test]
fn small_blocks_are_aligned_behind_a_header_and_freed_ranges_merge() {
    let mut pool = Pool::new();
    assert_eq!(pool.allocate(10, 0), None);
    pool.add_chunk(0x10000, 0x10000);
    let (a, block) = pool.allocate(10, 0x6f62_5344).unwrap();
    assert_eq!(a, 0x10010);
    assert_eq!(
        block,
        Block {
            start: 0x10000,
            span: 32,
            usable: 16,
            tag: 0x6f62_5344
        }
    );
    let (b, _) = pool.allocate(40, 0).unwrap();
    assert_eq!(b, 0x10030);
    let (c, _) = pool.allocate(16, 0).unwrap();
    assert_eq!(c, 0x10070);
    // Freeing a and b leaves one range in front of c that a 64-byte block
    // (80 bytes with its header) fits.
    pool.free(a).unwrap();
    pool.free(b).unwrap();
    assert_eq!(pool.allocate(64, 0).unwrap().0, 0x10010);
    assert_eq!(
        pool.free(0x10020),
        Err(xbox::pool::Error::NotABlock(0x10020))
    );
    let reused = pool.block(a).unwrap();
    assert_eq!(pool.free(a), Ok(reused));
    assert!(pool.free(a).is_err());
    pool.free(c).unwrap();
    assert_eq!(pool.live_blocks(), 0);
    assert_eq!(pool.free_bytes(), 0x10000);
}

#[test]
fn a_page_or_more_gets_whole_aligned_pages_without_a_header() {
    let mut pool = Pool::new();
    pool.add_chunk(0x20000, 0x10000);
    pool.allocate(100, 0).unwrap();
    let (address, block) = pool.allocate(0x1800, 0).unwrap();
    assert_eq!(address, 0x21000);
    assert_eq!(block.start, address);
    assert_eq!(block.usable, 0x2000);
    assert_eq!(Pool::chunk_for(0x1800), Some(0x10000));
    assert_eq!(Pool::chunk_for(0x20000), Some(0x22000));
}

fn kernel() -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x10000, 0x8000).unwrap();
    memory.map_zeroed(0x0300_0000, 0x10000).unwrap();
    let cpu = Cpu::new(0x10000, 0x0300_fff0);
    let kernel = Kernel::new(&mut memory, cpu, 0x0301_0000, 0x0300_0000).unwrap();
    (kernel, memory)
}

fn call(
    kernel: &mut Kernel,
    memory: &mut Memory,
    ordinal: u32,
    arguments: &[u32],
) -> Result<u32, String> {
    let sp = kernel.cpu.regs[ESP] - (arguments.len() as u32 + 1) * 4;
    memory.write32(sp, 0x10400).unwrap();
    for (index, &value) in arguments.iter().enumerate() {
        memory.write32(sp + (index as u32 + 1) * 4, value).unwrap();
    }
    let before = kernel.cpu.regs[ESP];
    kernel.cpu.regs[ESP] = sp;
    match kernel.dispatch(ordinal, memory) {
        Ok(_) => Ok(kernel.cpu.regs[EAX]),
        Err(error) => {
            kernel.cpu.regs[ESP] = before;
            Err(error.to_string())
        }
    }
}

#[test]
fn the_kernel_pool_grows_from_its_arena_and_checks_frees() {
    let (mut kernel, mut memory) = kernel();
    let tag = u32::from_le_bytes(*b"DSob");
    // ExAllocatePoolWithTag(0x30, 'DSob').
    let block = call(&mut kernel, &mut memory, 15, &[0x30, tag]).unwrap();
    assert_ne!(block, 0);
    assert_eq!(block % 16, 0);
    assert_eq!(memory.read32(block - 4), Ok(tag));
    assert_eq!(memory.read32(block - 8), Ok((0x40 / 8) << 16));
    memory.write32(block + 0x2c, 1).unwrap();
    // ExQueryPoolBlockSize; ExAllocatePool tags 'None'.
    assert_eq!(call(&mut kernel, &mut memory, 23, &[block]), Ok(0x30));
    let other = call(&mut kernel, &mut memory, 14, &[0x3000]).unwrap();
    assert_eq!(other % 0x1000, 0);
    assert_eq!(
        kernel.pool.block(other).unwrap().tag,
        u32::from_le_bytes(*b"None")
    );
    // ExFreePool, then a second free stops the run.
    call(&mut kernel, &mut memory, 17, &[block]).unwrap();
    assert!(
        call(&mut kernel, &mut memory, 17, &[block])
            .unwrap_err()
            .contains("not a pool block")
    );
    assert!(call(&mut kernel, &mut memory, 23, &[block]).is_err());
}
