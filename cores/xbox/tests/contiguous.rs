use xbox::contiguous::{
    Contiguous, Error, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE, PAGE_WRITECOMBINE,
};
use xbox::machine::{Machine, StopReason};
use xbox::memory::Memory;

mod common;
use common::{ENTRY, executable};

const TOP: u32 = 0x8000_0000 + (64 << 20) - 0x20000;

#[test]
fn allocations_come_from_the_top_of_ram_below_the_reserved_64k() {
    let (mut contiguous, mut memory) = (Contiguous::new(), Memory::new());
    let first = contiguous
        .allocate(&mut memory, 4096, 0, u32::MAX, 0, PAGE_READWRITE)
        .unwrap();
    assert_eq!(first, Some(TOP - 0x1000));
    let second = contiguous
        .allocate(&mut memory, 5000, 0, u32::MAX, 0, PAGE_READWRITE)
        .unwrap();
    assert_eq!(second, Some(TOP - 0x3000));
    assert_eq!(contiguous.allocated_bytes(), 3 * 4096);
    assert_eq!(memory.mapped_bytes(), 3 * 4096);
}

#[test]
fn cpu_window_and_gpu_physical_view_are_the_same_bytes() {
    let (mut contiguous, mut memory) = (Contiguous::new(), Memory::new());
    let base = contiguous
        .allocate(
            &mut memory,
            8192,
            0,
            u32::MAX,
            0,
            PAGE_READWRITE | PAGE_WRITECOMBINE,
        )
        .unwrap()
        .unwrap();
    assert_eq!(memory.read32(base + 4096), Ok(0));
    memory.write32(base + 4096, 0x1234_5678).unwrap();
    assert_eq!(
        memory.physical_address(base + 4096),
        Ok(base - 0x8000_0000 + 4096)
    );
    assert_eq!(
        memory.read_physical32(base - 0x8000_0000 + 4096),
        Ok(0x1234_5678)
    );
}

#[test]
fn range_and_alignment_are_honoured_and_a_misfit_is_null() {
    let (mut contiguous, mut memory) = (Contiguous::new(), Memory::new());
    let base = contiguous
        .allocate(
            &mut memory,
            4096,
            0x0010_0000,
            0x001f_ffff,
            0x10000,
            PAGE_READWRITE,
        )
        .unwrap()
        .unwrap();
    assert_eq!(base, 0x801f_0000);
    // The only aligned 64 KiB slot in this 128 KiB range is taken now.
    assert_eq!(
        contiguous.allocate(
            &mut memory,
            0x10000,
            0x001e_0000,
            0x001f_ffff,
            0x10000,
            PAGE_READWRITE
        ),
        Ok(Some(0x801e_0000))
    );
    assert_eq!(
        contiguous.allocate(
            &mut memory,
            0x10000,
            0x001e_0000,
            0x001f_ffff,
            0x10000,
            PAGE_READWRITE
        ),
        Ok(None)
    );
    assert_eq!(
        contiguous.allocate(&mut memory, 0, 0, u32::MAX, 0, PAGE_READWRITE),
        Ok(None)
    );
    assert_eq!(
        contiguous.allocate(&mut memory, 4096, 0x2000, 0x1000, 0, PAGE_READWRITE),
        Ok(None)
    );
}

#[test]
fn pages_used_by_other_mappings_are_skipped() {
    let (mut contiguous, mut memory) = (Contiguous::new(), Memory::new());
    memory.map_zeroed(TOP - 0x1000, 4096).unwrap();
    memory.write32(TOP - 0x1000, 0xaabb_ccdd).unwrap();
    let base = contiguous
        .allocate(&mut memory, 4096, 0, u32::MAX, 0, PAGE_READWRITE)
        .unwrap();
    assert_eq!(base, Some(TOP - 0x2000));
    assert_eq!(memory.read32(TOP - 0x1000), Ok(0xaabb_ccdd));
}

#[test]
fn queries_cover_interior_addresses_and_free_needs_the_base() {
    let (mut contiguous, mut memory) = (Contiguous::new(), Memory::new());
    let base = contiguous
        .allocate(
            &mut memory,
            3 * 4096,
            0,
            u32::MAX,
            0,
            PAGE_READWRITE | PAGE_NOCACHE,
        )
        .unwrap()
        .unwrap();
    assert_eq!(contiguous.size(base + 0x2345), Some(3 * 4096));
    assert_eq!(
        contiguous.protect(base + 0x1000),
        Some(PAGE_READWRITE | PAGE_NOCACHE)
    );
    assert_eq!(contiguous.size(base + 3 * 4096), None);
    assert_eq!(
        contiguous.free(&mut memory, base + 4096),
        Err(Error::NotAllocated(base + 4096))
    );
    contiguous.free(&mut memory, base).unwrap();
    assert!(contiguous.is_empty());
    assert_eq!(memory.mapped_bytes(), 0);
    assert!(memory.read32(base).is_err());
    assert_eq!(
        contiguous.free(&mut memory, base),
        Err(Error::NotAllocated(base))
    );
    // The freed pages are the first choice again.
    assert_eq!(
        contiguous.allocate(&mut memory, 4096, 0, u32::MAX, 0, PAGE_READWRITE),
        Ok(Some(TOP - 0x1000))
    );
}

#[test]
fn protection_outside_the_model_is_an_error_not_a_silent_success() {
    let (mut contiguous, mut memory) = (Contiguous::new(), Memory::new());
    for protect in [
        PAGE_READONLY,
        PAGE_READWRITE | PAGE_NOCACHE | PAGE_WRITECOMBINE,
        0x40,
    ] {
        assert_eq!(
            contiguous.allocate(&mut memory, 4096, 0, u32::MAX, 0, protect),
            Err(Error::UnsupportedProtection(protect))
        );
    }
    let base = contiguous
        .allocate(&mut memory, 2 * 4096, 0, u32::MAX, 0, PAGE_READWRITE)
        .unwrap()
        .unwrap();
    contiguous
        .set_protect(base, 2 * 4096, PAGE_READWRITE | PAGE_WRITECOMBINE)
        .unwrap();
    assert_eq!(
        contiguous.protect(base),
        Some(PAGE_READWRITE | PAGE_WRITECOMBINE)
    );
    // A page of the allocation can differ from the rest, and queries see it per page.
    contiguous.set_protect(base, 4096, PAGE_READWRITE).unwrap();
    assert_eq!(contiguous.protect(base), Some(PAGE_READWRITE));
    assert_eq!(contiguous.protect(base + 4096), Some(PAGE_READWRITE | PAGE_WRITECOMBINE));
    contiguous
        .set_protect(base + 4096, 4096, PAGE_READWRITE | PAGE_WRITECOMBINE)
        .unwrap();
    // Changing the whole allocation again clears the exception.
    contiguous.set_protect(base, 2 * 4096, PAGE_READWRITE).unwrap();
    assert_eq!(contiguous.protect(base + 4096), Some(PAGE_READWRITE));
    contiguous.set_protect(base, 4096, PAGE_READWRITE | PAGE_NOCACHE).unwrap();
    assert_eq!(contiguous.protect(base), Some(PAGE_READWRITE | PAGE_NOCACHE));
    contiguous.free(&mut memory, base).unwrap();
    assert_eq!(contiguous.protect(base), None);
    let base = contiguous
        .allocate(&mut memory, 2 * 4096, 0, u32::MAX, 0, PAGE_READWRITE)
        .unwrap()
        .unwrap();
    // The freed page's exception did not stay behind.
    assert_eq!(contiguous.protect(base), Some(PAGE_READWRITE));
    contiguous.persist(base, 4096, true).unwrap();
    assert!(contiguous.allocation(base).unwrap().persist);
    assert_eq!(
        contiguous.persist(base, 3 * 4096, true),
        Err(Error::NotAllocated(base))
    );
}

#[test]
fn guest_allocates_contiguous_memory_and_reads_its_physical_address() {
    let mut code = vec![];
    // push 4096; call [MmAllocateContiguousMemory]; mov [ENTRY+0x80], eax
    code.extend_from_slice(&[0x68, 0, 0x10, 0, 0, 0xff, 0x15]);
    code.extend_from_slice(&0x11080u32.to_le_bytes());
    code.push(0xa3);
    code.extend_from_slice(&(ENTRY + 0x80).to_le_bytes());
    // push eax; call [MmGetPhysicalAddress]; mov [ENTRY+0x84], eax; ret
    code.extend_from_slice(&[0x50, 0xff, 0x15]);
    code.extend_from_slice(&0x11084u32.to_le_bytes());
    code.push(0xa3);
    code.extend_from_slice(&(ENTRY + 0x84).to_le_bytes());
    code.push(0xc3);
    let mut machine = Machine::load_xbe(&executable(&code, &[165, 173])).unwrap();
    assert!(matches!(machine.run(100), StopReason::Finished));
    let base = machine.memory.read32(ENTRY + 0x80).unwrap();
    assert_eq!(base, TOP - 0x1000);
    assert_eq!(machine.memory.read32(ENTRY + 0x84), Ok(base - 0x8000_0000));
    assert_eq!(machine.kernel_calls.get(&165), Some(&1));
    assert_eq!(machine.kernel_calls.get(&173), Some(&1));
}
