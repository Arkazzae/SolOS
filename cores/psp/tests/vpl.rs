use psp::kernel::{Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const OUT: u32 = ENTRY + 0x1100;
const INFO: u32 = ENTRY + 0x1200;
const TIMER: u32 = ENTRY + 0x1300;
const CREATE: u32 = 0x56c0_39b5;
const DELETE: u32 = 0x89b3_d48c;
const ALLOCATE: u32 = 0xbed2_7435;
const TRY: u32 = 0xaf36_d708;
const FREE: u32 = 0xb736_e9ff;
const CANCEL: u32 = 0x1d37_1b8a;
const REFER: u32 = 0x3981_0265;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"variable-pool\0").unwrap();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x4000,
            flags: 7,
        }],
        ENTRY,
    )
    .unwrap();
    (kernel, cpu, memory)
}
fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "ThreadManForUser".into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import), "{nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}
fn pool(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, attr: u32, size: u32) -> u32 {
    let id = call(k, c, m, CREATE, &[NAME, 2, attr, size, 0]);
    assert!((0x100..0x8000_0000).contains(&id));
    id
}
fn allocate(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32, size: u32) -> u32 {
    assert_eq!(call(k, c, m, TRY, &[id, size, OUT]), 0);
    m.read_u32(OUT).unwrap()
}
fn worker(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = call(
        k,
        c,
        m,
        0x446d_8de6,
        &[NAME, ENTRY + 0x100, priority, 0x1000, 0, 0],
    );
    call(k, c, m, 0xf475_845d, &[id, 0, 0]);
    id
}
fn info(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> (u32, u32, u32) {
    m.write_u32(INFO, 52).unwrap();
    assert_eq!(call(k, c, m, REFER, &[id, INFO]), 0);
    (
        m.read_u32(INFO + 40).unwrap(),
        m.read_u32(INFO + 44).unwrap(),
        m.read_u32(INFO + 48).unwrap(),
    )
}

#[test]
fn vpl_guest_metadata_and_allocation_order_match_hardware_vectors() {
    // pspautotests/threads/vpl/order.expected: 0x100-byte pool,
    // allocation headers E0/C8/B0, each 0x18 bytes for 16-byte payloads.
    let (mut k, mut c, mut m) = setup();
    let id = pool(&mut k, &mut c, &mut m, 0x4300, 0x100);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0xe0, 0xe0, 0));
    let a = allocate(&mut k, &mut c, &mut m, id, 16);
    let base = a - 0xe8;
    assert_eq!(m.read_u32(base).unwrap(), base);
    assert_eq!(m.read_u32(base + 4).unwrap(), base);
    assert_eq!(m.read_u32(base + 8).unwrap(), base + 7);
    assert_eq!(m.read_u32(base + 12).unwrap(), 0xf8);
    assert_eq!(m.read_u32(base + 16).unwrap(), 3);
    assert_eq!(m.read_u32(base + 20).unwrap(), base + 0xf8);
    assert_eq!(m.read_u32(base + 0x18).unwrap(), base + 0xf8);
    assert_eq!(m.read_u32(base + 0x1c).unwrap(), 0xc8 / 8);
    assert_eq!(m.read_u32(a - 8).unwrap(), base + 8);
    assert_eq!(m.read_u32(a - 4).unwrap(), 3);
    let b = allocate(&mut k, &mut c, &mut m, id, 16);
    let d = allocate(&mut k, &mut c, &mut m, id, 16);
    assert_eq!(
        [a - 8 - base, b - 8 - base, d - 8 - base],
        [0xe0, 0xc8, 0xb0]
    );
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0xe0, 0x98, 0));
    m.load(a, b"kept").unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, b]), 0);
    assert_eq!(m.read(a, 4).unwrap(), b"kept");
    assert_eq!(m.read_u32(base + 20).unwrap(), base + 0x18);
    assert_eq!(m.read_u32(base + 0x18).unwrap(), base + 0xc8);
    assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, a]), 0);
    assert_eq!(m.read_u32(base + 20).unwrap(), base + 0xc8);
    assert_eq!(m.read_u32(base + 0xcc).unwrap(), 0x30 / 8);
    assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, d]), 0);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0xe0, 0xe0, 0));
    assert_eq!(m.read_u32(base + 16).unwrap(), 0);
    assert_eq!(m.read_u32(base + 20).unwrap(), base + 0x18);
    assert_eq!(m.read_u32(base + 0x1c).unwrap(), 0xe0 / 8);
    assert_eq!(allocate(&mut k, &mut c, &mut m, id, 16), a);
}

#[test]
fn suballocations_use_eight_byte_units_and_cannot_use_backing_padding() {
    let (mut k, mut c, mut m) = setup();
    let id = pool(&mut k, &mut c, &mut m, 0, 0x31);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0x18, 0x18, 0));
    let a = allocate(&mut k, &mut c, &mut m, id, 16);
    assert_eq!(a & 7, 0);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0x18, 0, 0));
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY, &[id, 1, OUT]),
        0x8002_0190
    );
    let tiny = pool(&mut k, &mut c, &mut m, 0, 1);
    assert_eq!(info(&mut k, &mut c, &mut m, tiny), (0xfe0, 0xfe0, 0));
}

#[test]
fn wrong_pool_interior_double_free_and_corrupted_header_are_rejected() {
    let (mut k, mut c, mut m) = setup();
    let id = pool(&mut k, &mut c, &mut m, 0, 0x100);
    let other = pool(&mut k, &mut c, &mut m, 0, 0x100);
    let a = allocate(&mut k, &mut c, &mut m, id, 16);
    for (pool, pointer) in [(id, a + 1), (id, a + 8), (other, a), (id, 0)] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, FREE, &[pool, pointer]),
            0x8002_01b6
        );
    }
    let marker = m.read_u32(a - 8).unwrap();
    m.write_u32(a - 8, 0).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, a]), 0x8002_01b6);
    m.write_u32(a - 8, marker).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, a]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, a]), 0x8002_01b6);
}

#[test]
fn fifo_queue_blocks_at_large_head_while_skip_policy_can_satisfy_later_waiter() {
    for attr in [0, 0x200] {
        let (mut k, mut c, mut m) = setup();
        let id = pool(&mut k, &mut c, &mut m, attr, 0x100);
        let small = allocate(&mut k, &mut c, &mut m, id, 80);
        allocate(&mut k, &mut c, &mut m, id, 128);
        let first = worker(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, ALLOCATE, &[id, 160, OUT + 4, 0]);
        let second = worker(&mut k, &mut c, &mut m, 0x08);
        m.write_u32(OUT + 8, 0xfeed_beef).unwrap();
        call(&mut k, &mut c, &mut m, ALLOCATE, &[id, 16, OUT + 8, 0]);
        assert_eq!(k.current_thread(), 1);
        call(&mut k, &mut c, &mut m, FREE, &[id, small]);
        assert!(matches!(
            k.threads().find(|t| t.id == first).unwrap().state,
            ThreadState::WaitingVpl { .. }
        ));
        if attr == 0 {
            assert_eq!(k.current_thread(), 1);
            assert_eq!(m.read_u32(OUT + 8).unwrap(), 0xfeed_beef);
            // TryAllocate deliberately bypasses the FIFO waiting queue.
            assert_eq!(call(&mut k, &mut c, &mut m, TRY, &[id, 8, OUT + 12]), 0);
        } else {
            assert_eq!(k.current_thread(), second);
            assert_eq!(c.r[2], 0);
            assert_ne!(m.read_u32(OUT + 8).unwrap(), 0xfeed_beef);
        }
    }
}

#[test]
fn priority_attribute_changes_allocation_handoff_order() {
    for attr in [0, 0x100] {
        let (mut k, mut c, mut m) = setup();
        let id = pool(&mut k, &mut c, &mut m, attr, 0x100);
        let full = allocate(&mut k, &mut c, &mut m, id, 0xd8);
        worker(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, ALLOCATE, &[id, 16, OUT + 4, 0]);
        worker(&mut k, &mut c, &mut m, 0x08);
        call(&mut k, &mut c, &mut m, ALLOCATE, &[id, 16, OUT + 8, 0]);
        call(&mut k, &mut c, &mut m, FREE, &[id, full]);
        let first = m.read_u32(OUT + 4).unwrap();
        let second = m.read_u32(OUT + 8).unwrap();
        assert_eq!(first > second, attr == 0);
        assert_eq!(info(&mut k, &mut c, &mut m, id).2, 0);
    }
}

#[test]
fn timeout_returns_without_allocating_or_touching_the_result_pointer() {
    let (mut k, mut c, mut m) = setup();
    let id = pool(&mut k, &mut c, &mut m, 0, 0x100);
    allocate(&mut k, &mut c, &mut m, id, 0xd8);
    let waiter = worker(&mut k, &mut c, &mut m, 0x10);
    m.write_u32(OUT + 4, 0xfeed_beef).unwrap();
    m.write_u32(TIMER, 91).unwrap();
    call(&mut k, &mut c, &mut m, ALLOCATE, &[id, 16, OUT + 4, TIMER]);
    assert_eq!(k.current_thread(), 1);
    k.clock_us += 91;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), waiter);
    assert_eq!(c.r[2], 0x8002_01a8);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0xfeed_beef);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0xe0, 0, 0));
}

#[test]
fn cancel_retains_allocations_and_delete_wakes_then_returns_backing_memory() {
    for (operation, result) in [(CANCEL, 0x8002_01a9), (DELETE, 0x8002_01b5)] {
        let (mut k, mut c, mut m) = setup();
        let id = pool(&mut k, &mut c, &mut m, 0, 0x100);
        let full = allocate(&mut k, &mut c, &mut m, id, 0xd8);
        let waiter = worker(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, ALLOCATE, &[id, 16, OUT + 4, 0]);
        call(&mut k, &mut c, &mut m, operation, &[id, OUT + 8]);
        assert_eq!(k.current_thread(), waiter);
        assert_eq!(c.r[2], result);
        if operation == CANCEL {
            assert_eq!(m.read_u32(OUT + 8).unwrap(), 1);
            assert_eq!(info(&mut k, &mut c, &mut m, id), (0xe0, 0, 0));
            assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, full]), 0);
        } else {
            assert_eq!(call(&mut k, &mut c, &mut m, FREE, &[id, full]), 0x8002_019c);
            let next = pool(&mut k, &mut c, &mut m, 0, 0x100);
            assert_eq!(allocate(&mut k, &mut c, &mut m, next, 0xd8), full);
        }
    }
}

#[test]
fn validation_precedes_pool_mutation_and_size_overflows_are_explicit() {
    let (mut k, mut c, mut m) = setup();
    for (size, error) in [(0, 0x8002_01b7), (u32::MAX, 0x8002_0190)] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, CREATE, &[NAME, 2, 0, size, 0]),
            error
        );
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE, &[NAME, 2, 0x800, 0x100, 0]),
        0x8002_0191
    );
    let id = pool(&mut k, &mut c, &mut m, 0, 0x100);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY, &[id, 0, OUT]),
        0x8002_01b7
    );
    for output in [0, OUT + 1, 0x0a00_0000] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, TRY, &[id, 16, output]),
            0x8002_00d3
        );
    }
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0xe0, 0xe0, 0));
}
