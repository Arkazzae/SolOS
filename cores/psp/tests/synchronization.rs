use psp::kernel::{Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const OUT: u32 = ENTRY + 0x1100;
const INFO: u32 = ENTRY + 0x1200;
const TIMER: u32 = ENTRY + 0x1300;
const CREATE_EVENT: u32 = 0x55c2_0a00;
const WAIT_EVENT: u32 = 0x402f_cf22;
const POLL_EVENT: u32 = 0x30fd_48f0;
const SET_EVENT: u32 = 0x1fb1_5a32;
const CLEAR_EVENT: u32 = 0x8123_46e4;
const CANCEL_EVENT: u32 = 0xcd20_3292;
const DELETE_EVENT: u32 = 0xef9e_4c70;
const REFER_EVENT: u32 = 0xa66b_0120;
const CREATE_FPL: u32 = 0xc07b_b470;
const ALLOCATE_FPL: u32 = 0xd979_e9bf;
const TRY_FPL: u32 = 0x623a_e665;
const FREE_FPL: u32 = 0xf641_4a71;
const CANCEL_FPL: u32 = 0xa8aa_591f;
const DELETE_FPL: u32 = 0xed14_10e0;
const REFER_FPL: u32 = 0xd819_9e4c;

const CREATE_MUTEX: u32 = 0xb7d0_98c6;
const LOCK_MUTEX: u32 = 0xb011_b11f;
const TRY_MUTEX: u32 = 0x0ddc_d2c9;
const UNLOCK_MUTEX: u32 = 0x6b30_100f;
const DELETE_MUTEX: u32 = 0xf817_0fbe;
const CANCEL_MUTEX: u32 = 0x87d9_223c;
const REFER_MUTEX: u32 = 0xa9c2_cb9a;
const WORKAREA: u32 = ENTRY + 0x1400;

fn lw_call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "Kernel_Library".into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

#[test]
fn mutex_recursion_overflow_underflow_and_status_have_real_ownership() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 2, 0]),
        0x8002_01bd
    );
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0x200, 2, 0]);
    assert_eq!(call(&mut k, &mut c, &mut m, LOCK_MUTEX, &[id, 3, 0]), 0);
    assert_eq!(
        call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 6]),
        0x8002_01c7
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            LOCK_MUTEX,
            &[id, i32::MAX as u32, 0]
        ),
        0x8002_01c6
    );
    m.write_u32(INFO, 56).unwrap();
    call(&mut k, &mut c, &mut m, REFER_MUTEX, &[id, INFO]);
    assert_eq!(m.read_u32(INFO).unwrap(), 56);
    assert_eq!(m.read_u32(INFO + 40).unwrap(), 2);
    assert_eq!(m.read_u32(INFO + 44).unwrap(), 5);
    assert_eq!(m.read_u32(INFO + 48).unwrap(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 5]), 0);
    call(&mut k, &mut c, &mut m, REFER_MUTEX, &[id, INFO]);
    assert_eq!(m.read_u32(INFO + 44).unwrap(), 0);
    assert_eq!(m.read_u32(INFO + 48).unwrap(), u32::MAX);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_MUTEX, &[0x777, 1]),
        0x8002_01c3
    );
}

#[test]
fn mutex_trylock_and_nonowner_unlock_fail_without_transferring_ownership() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 1, 0]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_MUTEX, &[id, 1]),
        0x8002_01c8
    );
    let gate = event(&mut k, &mut c, &mut m, 0, 0);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, WAIT_EVENT, &[gate, 1, 0, 0, 0]);
    assert_eq!(k.current_thread(), other);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_MUTEX, &[id, 1]),
        0x8002_01c4
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 1]),
        0x8002_01c5
    );
    call(&mut k, &mut c, &mut m, SET_EVENT, &[gate, 1]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 1]), 0);
}

#[test]
fn mutex_unlock_handoff_obeys_fifo_or_current_thread_priority() {
    for attr in [0, 0x100] {
        let (mut k, mut c, mut m) = setup();
        let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, attr, 1, 0]);
        let first = worker(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, LOCK_MUTEX, &[id, 1, 0]);
        assert_eq!(k.current_thread(), 1);
        let second = worker(&mut k, &mut c, &mut m, 0x08);
        call(&mut k, &mut c, &mut m, LOCK_MUTEX, &[id, 1, 0]);
        assert_eq!(k.current_thread(), 1);
        call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 1]);
        assert_eq!(k.current_thread(), if attr == 0 { first } else { second });
        assert_eq!(c.r[2], 0);
        m.write_u32(INFO, 56).unwrap();
        call(&mut k, &mut c, &mut m, REFER_MUTEX, &[id, INFO]);
        assert_eq!(m.read_u32(INFO + 44).unwrap(), 1);
        assert_eq!(m.read_u32(INFO + 48).unwrap(), k.current_thread());
        assert_eq!(m.read_u32(INFO + 52).unwrap(), 1);
    }
}

#[test]
fn mutex_cancel_and_delete_wake_waiters_with_distinct_errors() {
    for (operation, result) in [(CANCEL_MUTEX, 0x8002_01a9), (DELETE_MUTEX, 0x8002_01b5)] {
        let (mut k, mut c, mut m) = setup();
        let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 1, 0]);
        let waiter = worker(&mut k, &mut c, &mut m, 0x10);
        m.write_u32(TIMER, 500).unwrap();
        call(&mut k, &mut c, &mut m, LOCK_MUTEX, &[id, 1, TIMER]);
        assert_eq!(k.current_thread(), 1);
        k.clock_us += 37;
        call(&mut k, &mut c, &mut m, operation, &[id, 0, OUT]);
        assert_eq!(k.current_thread(), waiter);
        assert_eq!(c.r[2], result);
        assert_eq!(m.read_u32(TIMER).unwrap(), 463);
        if operation == CANCEL_MUTEX {
            assert_eq!(m.read_u32(OUT).unwrap(), 1);
            assert_eq!(call(&mut k, &mut c, &mut m, TRY_MUTEX, &[id, 1]), 0);
        } else {
            assert_eq!(
                call(&mut k, &mut c, &mut m, TRY_MUTEX, &[id, 1]),
                0x8002_01c3
            );
        }
    }
}

#[test]
fn terminating_a_mutex_owner_releases_and_hands_off_its_lock() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
    let owner = worker(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, LOCK_MUTEX, &[id, 1, 0]);
    call(&mut k, &mut c, &mut m, 0xcead_eb47, &[100]);
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, LOCK_MUTEX, &[id, 1, 0]);
    assert_eq!(k.current_thread(), owner);
    c.r[2] = 7;
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], 0);
    m.write_u32(INFO, 56).unwrap();
    call(&mut k, &mut c, &mut m, REFER_MUTEX, &[id, INFO]);
    assert_eq!(m.read_u32(INFO + 48).unwrap(), 1);
}

#[test]
fn lightweight_mutex_create_and_guest_fast_paths_share_the_same_workarea() {
    let (mut k, mut c, mut m) = setup();
    m.fill(WORKAREA - 4, 40, 0xcc).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x19cf_f145,
            &[WORKAREA, NAME, 0, 0, 0]
        ),
        0
    );
    let id = m.read_u32(WORKAREA + 16).unwrap();
    assert!((0x100..0x8000_0000).contains(&id));
    assert_eq!(m.read_u32(WORKAREA - 4).unwrap(), 0xcccc_cccc);
    assert_eq!(m.read_u32(WORKAREA + 32).unwrap(), 0xcccc_cccc);
    assert_eq!(m.read_u32(WORKAREA).unwrap(), 0);
    assert_eq!(m.read_u32(WORKAREA + 4).unwrap(), 0);
    m.write_u32(WORKAREA, 1).unwrap(); // Guest inline lock path.
    m.write_u32(WORKAREA + 4, 1).unwrap();
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0xdc69_2ee3, &[WORKAREA, 1]),
        0x8002_01cf
    );
    // The 6.00 SDK's TryLockLwMutex (Final Fantasy IV) is the same call.
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0x3743_1849, &[WORKAREA, 1]),
        0x8002_01cf
    );
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0x15b6_446b, &[WORKAREA, 1]),
        0
    );
    assert_eq!(m.read_u32(WORKAREA + 4).unwrap(), 0);
    assert_eq!(
        lw_call(
            &mut k,
            &mut c,
            &mut m,
            0xbea4_6419,
            &[WORKAREA | 0x4000_0000, 1, 0]
        ),
        0
    );
    assert_eq!(m.read_u32(WORKAREA).unwrap(), 1);
    assert_eq!(m.read_u32(WORKAREA + 4).unwrap(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x6010_7536, &[WORKAREA]), 0);
    assert_eq!(m.read_u32(WORKAREA + 16).unwrap(), u32::MAX);
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0xdc69_2ee3, &[WORKAREA, 1]),
        0x8002_01ca
    );
}

#[test]
fn lightweight_mutex_wait_handoff_updates_owner_count_and_waiter_words() {
    let (mut k, mut c, mut m) = setup();
    call(
        &mut k,
        &mut c,
        &mut m,
        0x19cf_f145,
        &[WORKAREA, NAME, 0x200, 2, 0],
    );
    let waiter = worker(&mut k, &mut c, &mut m, 0x10);
    lw_call(&mut k, &mut c, &mut m, 0xbea4_6419, &[WORKAREA, 3, 0]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(m.read_u32(WORKAREA + 12).unwrap(), 1);
    lw_call(&mut k, &mut c, &mut m, 0x15b6_446b, &[WORKAREA, 2]);
    assert_eq!(k.current_thread(), waiter);
    assert_eq!(c.r[2], 0);
    assert_eq!(m.read_u32(WORKAREA).unwrap(), 3);
    assert_eq!(m.read_u32(WORKAREA + 4).unwrap(), waiter);
    assert_eq!(m.read_u32(WORKAREA + 12).unwrap(), 0);
    m.write_u32(INFO, 64).unwrap();
    lw_call(&mut k, &mut c, &mut m, 0xc173_4599, &[WORKAREA, INFO]);
    assert_eq!(m.read_u32(INFO).unwrap(), 64);
    assert_eq!(m.read_u32(INFO + 44).unwrap(), WORKAREA);
    assert_eq!(m.read_u32(INFO + 52).unwrap(), 3);
    assert_eq!(m.read_u32(INFO + 56).unwrap(), waiter);
}

#[test]
fn lightweight_mutex_timeout_preserves_owner_and_removes_wait_queue_entry() {
    let (mut k, mut c, mut m) = setup();
    call(
        &mut k,
        &mut c,
        &mut m,
        0x19cf_f145,
        &[WORKAREA, NAME, 0, 1, 0],
    );
    let waiter = worker(&mut k, &mut c, &mut m, 0x10);
    m.write_u32(TIMER, 77).unwrap();
    lw_call(&mut k, &mut c, &mut m, 0xbea4_6419, &[WORKAREA, 1, TIMER]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(m.read_u32(WORKAREA + 12).unwrap(), 1);
    k.clock_us += 77;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), waiter);
    assert_eq!(c.r[2], 0x8002_01a8);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    assert_eq!(m.read_u32(WORKAREA + 12).unwrap(), 0);
    assert_eq!(m.read_u32(WORKAREA).unwrap(), 1);
    assert_eq!(m.read_u32(WORKAREA + 4).unwrap(), 1);
}

#[test]
fn mutex_invalid_arguments_and_unknown_lightweight_workareas_are_explicit() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0x400, 0, 0]),
        0x8002_0191
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x19cf_f145,
            &[WORKAREA + 1, NAME, 0, 0, 0]
        ),
        0x8002_00d3
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0x19cf_f145,
            &[WORKAREA, NAME, 0x400, 0, 0]
        ),
        0x8002_0191
    );
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0xdc69_2ee3, &[WORKAREA, 1]),
        0x8002_01ca
    );
    call(
        &mut k,
        &mut c,
        &mut m,
        0x19cf_f145,
        &[WORKAREA, NAME, 0, 0, 0],
    );
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0xdc69_2ee3, &[WORKAREA, 0]),
        0x8002_01bd
    );
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0xdc69_2ee3, &[WORKAREA, 2]),
        0x8002_01bd
    );
    m.write_u32(WORKAREA + 16, 0x777).unwrap();
    assert_eq!(
        lw_call(&mut k, &mut c, &mut m, 0xdc69_2ee3, &[WORKAREA, 1]),
        0x8002_01ca
    );
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"sync-test\0").unwrap();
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

fn call(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "ThreadManForUser".into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import), "unsupported NID {nid:08x}");
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

fn worker(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, priority: u32) -> u32 {
    let id = call(
        kernel,
        cpu,
        memory,
        0x446d_8de6,
        &[NAME, ENTRY + 0x100, priority, 0x1000, 0, 0],
    );
    assert!(id < 0x8000_0000);
    call(kernel, cpu, memory, 0xf475_845d, &[id, 0, 0]);
    id
}

fn event(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, attr: u32, bits: u32) -> u32 {
    call(kernel, cpu, memory, CREATE_EVENT, &[NAME, attr, bits, 0])
}

fn fpl(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    attr: u32,
    size: u32,
    count: u32,
) -> u32 {
    call(
        kernel,
        cpu,
        memory,
        CREATE_FPL,
        &[NAME, 2, attr, size, count, 0],
    )
}

#[test]
fn event_poll_modes_clear_pattern_clear_all_and_retain_mask() {
    let (mut k, mut c, mut m) = setup();
    let id = event(&mut k, &mut c, &mut m, 0x200, 0b1011);
    assert_eq!(
        call(&mut k, &mut c, &mut m, POLL_EVENT, &[id, 0b1100, 0, OUT]),
        0x8002_01af
    );
    assert_eq!(m.read_u32(OUT).unwrap(), 0b1011);
    assert_eq!(
        call(&mut k, &mut c, &mut m, POLL_EVENT, &[id, 0b1100, 0x21, OUT]),
        0
    );
    assert_eq!(m.read_u32(OUT).unwrap(), 0b1011);
    call(&mut k, &mut c, &mut m, CLEAR_EVENT, &[id, 0b0010]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, POLL_EVENT, &[id, 2, 0x10, OUT]),
        0
    );
    assert_eq!(m.read_u32(OUT).unwrap(), 2);
    assert_eq!(
        call(&mut k, &mut c, &mut m, POLL_EVENT, &[id, 1, 1, OUT]),
        0x8002_01af
    );
    assert_eq!(m.read_u32(OUT).unwrap(), 0);
}

#[test]
fn event_wait_blocks_without_writing_and_set_restores_waiting_context() {
    let (mut k, mut c, mut m) = setup();
    let id = event(&mut k, &mut c, &mut m, 0, 1);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(OUT, 0xfeed_beef).unwrap();
    c.r[16] = 0x1234_5678;
    call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 3, 0, OUT, 0]);
    assert_eq!(k.current_thread(), other);
    assert_eq!(m.read_u32(OUT).unwrap(), 0xfeed_beef);
    assert!(
        matches!(k.threads().find(|t| t.id == 1).unwrap().state, ThreadState::WaitingEvent { id: x, .. } if x == id)
    );
    call(&mut k, &mut c, &mut m, SET_EVENT, &[id, 2]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.r[16], 0x1234_5678);
    assert_eq!(m.read_u32(OUT).unwrap(), 3);
}

#[test]
fn event_fifo_clear_can_keep_a_later_waiter_blocked() {
    let (mut k, mut c, mut m) = setup();
    let id = event(&mut k, &mut c, &mut m, 0x200, 0);
    let first = worker(&mut k, &mut c, &mut m, 0x30);
    let second = worker(&mut k, &mut c, &mut m, 0x40);
    call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 1, 0x20, OUT, 0]);
    assert_eq!(k.current_thread(), first);
    call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 1, 0, OUT + 4, 0]);
    assert_eq!(k.current_thread(), second);
    call(&mut k, &mut c, &mut m, SET_EVENT, &[id, 1]);
    assert_eq!(k.current_thread(), 1);
    assert!(matches!(
        k.threads().find(|t| t.id == first).unwrap().state,
        ThreadState::WaitingEvent { .. }
    ));
    call(&mut k, &mut c, &mut m, SET_EVENT, &[id, 1]);
    assert_eq!(
        k.threads().find(|t| t.id == first).unwrap().state,
        ThreadState::Ready
    );
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 1);
}

#[test]
fn single_waiter_event_rejects_another_waiter_and_poll() {
    let (mut k, mut c, mut m) = setup();
    let id = event(&mut k, &mut c, &mut m, 0, 0);
    worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 1, 0, OUT, 0]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 2, 0, OUT + 4, 0]),
        0x8002_01b0
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, POLL_EVENT, &[id, 2, 0, OUT + 4]),
        0x8002_01b0
    );
}

#[test]
fn event_timeout_advances_idle_clock_and_returns_current_pattern() {
    let (mut k, mut c, mut m) = setup();
    let id = event(&mut k, &mut c, &mut m, 0, 0x40);
    m.write_u32(TIMER, 137).unwrap();
    m.write_u32(OUT, 0xfeed_beef).unwrap();
    let start = k.clock_us;
    assert_eq!(
        call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 1, 0, OUT, TIMER]),
        0x8002_01a8
    );
    assert_eq!(k.clock_us, start + 137);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    assert_eq!(m.read_u32(OUT).unwrap(), 0x40);
    assert_eq!(k.current_thread(), 1);
}

#[test]
fn event_cancel_and_delete_wake_with_distinct_results_and_patterns() {
    for (nid, expected, pattern) in [
        (CANCEL_EVENT, 0x8002_01a9, 0x33),
        (DELETE_EVENT, 0x8002_01b5, 0x20),
    ] {
        let (mut k, mut c, mut m) = setup();
        let id = event(&mut k, &mut c, &mut m, 0x200, 0x20);
        worker(&mut k, &mut c, &mut m, 0x30);
        m.write_u32(TIMER, 1000).unwrap();
        call(&mut k, &mut c, &mut m, WAIT_EVENT, &[id, 1, 0, OUT, TIMER]);
        k.clock_us += 71;
        call(&mut k, &mut c, &mut m, nid, &[id, 0x33, OUT + 8]);
        assert_eq!(k.current_thread(), 1);
        assert_eq!(c.r[2], expected);
        assert_eq!(m.read_u32(OUT).unwrap(), pattern);
        assert_eq!(m.read_u32(TIMER).unwrap(), 929);
        if nid == CANCEL_EVENT {
            assert_eq!(m.read_u32(OUT + 8).unwrap(), 1);
        } else {
            assert_eq!(
                call(&mut k, &mut c, &mut m, SET_EVENT, &[id, 1]),
                0x8002_019a
            );
        }
    }
}

#[test]
fn event_status_and_invalid_arguments_do_not_mutate_pattern() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(event(&mut k, &mut c, &mut m, 0x100, 0), 0x8002_0191);
    let id = event(&mut k, &mut c, &mut m, 0x200, 0x81);
    for (bits, mode, out, error) in [
        (0, 0, OUT, 0x8002_01b1),
        (1, 2, OUT, 0x8002_0195),
        (1, 0x30, OUT, 0x8002_0195),
        (1, 0x20, OUT + 1, 0x8002_00d3),
    ] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, POLL_EVENT, &[id, bits, mode, out]),
            error
        );
    }
    m.write_u32(INFO, 52).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, REFER_EVENT, &[id, INFO]), 0);
    assert_eq!(m.read_u32(INFO).unwrap(), 52);
    assert_eq!(m.read(INFO + 4, 10).unwrap(), b"sync-test\0");
    assert_eq!(m.read_u32(INFO + 36).unwrap(), 0x200);
    assert_eq!(m.read_u32(INFO + 40).unwrap(), 0x81);
    assert_eq!(m.read_u32(INFO + 44).unwrap(), 0x81);
    assert_eq!(m.read_u32(INFO + 48).unwrap(), 0);
    m.write_u32(INFO, 0).unwrap();
    m.write_u32(INFO + 4, 0x1234_5678).unwrap();
    call(&mut k, &mut c, &mut m, REFER_EVENT, &[id, INFO]);
    assert_eq!(m.read_u32(INFO + 4).unwrap(), 0x1234_5678);
}

#[test]
fn fpl_allocates_aligned_blocks_inside_one_backing_allocation() {
    let (mut k, mut c, mut m) = setup();
    let id = fpl(&mut k, &mut c, &mut m, 0, 5, 3);
    let mut blocks = Vec::new();
    for i in 0..3 {
        assert_eq!(call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + i * 4]), 0);
        blocks.push(m.read_u32(OUT + i * 4).unwrap());
    }
    assert_eq!(blocks[1] - blocks[0], 8);
    assert_eq!(blocks[2] - blocks[1], 8);
    assert_eq!(blocks[0] % 256, 0);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + 16]),
        0x8002_0190
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, FREE_FPL, &[id, blocks[1] + 1]),
        0x8002_01b6
    );
    assert_eq!(call(&mut k, &mut c, &mut m, FREE_FPL, &[id, blocks[1]]), 0);
    assert_eq!(
        call(&mut k, &mut c, &mut m, FREE_FPL, &[id, blocks[1]]),
        0x8002_01b6
    );
    assert_eq!(call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + 16]), 0);
    assert_eq!(m.read_u32(OUT + 16).unwrap(), blocks[1]);
}

#[test]
fn fpl_alignment_options_high_memory_and_status_are_observable() {
    let (mut k, mut c, mut m) = setup();
    m.write_u32(INFO, 8).unwrap();
    m.write_u32(INFO + 4, 64).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        CREATE_FPL,
        &[NAME, 2, 0x4000, 5, 2, INFO],
    );
    call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT]);
    call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + 4]);
    let a = m.read_u32(OUT).unwrap();
    assert!(a >= 0x09f0_0000);
    assert_eq!(a % 64, 0);
    assert_eq!(m.read_u32(OUT + 4).unwrap() - a, 64);
    m.write_u32(INFO, 56).unwrap();
    call(&mut k, &mut c, &mut m, REFER_FPL, &[id, INFO]);
    assert_eq!(m.read_u32(INFO).unwrap(), 56);
    assert_eq!(m.read_u32(INFO + 36).unwrap(), 0x4000);
    assert_eq!(m.read_u32(INFO + 40).unwrap(), 5);
    assert_eq!(m.read_u32(INFO + 44).unwrap(), 2);
    assert_eq!(m.read_u32(INFO + 48).unwrap(), 0);
}

#[test]
fn fpl_free_hands_block_to_waiter_before_another_allocation() {
    let (mut k, mut c, mut m) = setup();
    let id = fpl(&mut k, &mut c, &mut m, 0, 16, 1);
    call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT]);
    let block = m.read_u32(OUT).unwrap();
    worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(OUT + 4, 0xfeed_beef).unwrap();
    call(&mut k, &mut c, &mut m, ALLOCATE_FPL, &[id, OUT + 4, 0]);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0xfeed_beef);
    call(&mut k, &mut c, &mut m, FREE_FPL, &[id, block]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], 0);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), block);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + 8]),
        0x8002_0190
    );
}

#[test]
fn fpl_wait_queue_obeys_fifo_or_priority_attribute() {
    for attr in [0, 0x100] {
        let (mut k, mut c, mut m) = setup();
        let id = fpl(&mut k, &mut c, &mut m, attr, 16, 1);
        call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT]);
        let block = m.read_u32(OUT).unwrap();
        let first = worker(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, ALLOCATE_FPL, &[id, OUT + 4, 0]);
        assert_eq!(k.current_thread(), 1);
        let second = worker(&mut k, &mut c, &mut m, 0x08);
        call(&mut k, &mut c, &mut m, ALLOCATE_FPL, &[id, OUT + 8, 0]);
        assert_eq!(k.current_thread(), 1);
        call(&mut k, &mut c, &mut m, FREE_FPL, &[id, block]);
        assert_eq!(k.current_thread(), if attr == 0 { first } else { second });
        assert_eq!(c.r[2], 0);
        assert_eq!(
            m.read_u32(if attr == 0 { OUT + 4 } else { OUT + 8 })
                .unwrap(),
            block
        );
    }
}

#[test]
fn fpl_timeout_does_not_produce_a_block_or_consume_allocated_memory() {
    let (mut k, mut c, mut m) = setup();
    let id = fpl(&mut k, &mut c, &mut m, 0, 32, 1);
    call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT]);
    m.write_u32(OUT + 4, 0xfeed_beef).unwrap();
    m.write_u32(TIMER, 99).unwrap();
    let before = k.clock_us;
    assert_eq!(
        call(&mut k, &mut c, &mut m, ALLOCATE_FPL, &[id, OUT + 4, TIMER]),
        0x8002_01a8
    );
    assert_eq!(k.clock_us, before + 99);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0xfeed_beef);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + 4]),
        0x8002_0190
    );
}

#[test]
fn fpl_cancel_keeps_allocations_delete_returns_backing_memory() {
    let (mut k, mut c, mut m) = setup();
    let id = fpl(&mut k, &mut c, &mut m, 0, 32, 1);
    call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT]);
    let block = m.read_u32(OUT).unwrap();
    worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, ALLOCATE_FPL, &[id, OUT + 4, 0]);
    call(&mut k, &mut c, &mut m, CANCEL_FPL, &[id, OUT + 8]);
    assert_eq!(c.r[2], 0x8002_01a9);
    assert_eq!(m.read_u32(OUT + 8).unwrap(), 1);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT + 4]),
        0x8002_0190
    );
    call(&mut k, &mut c, &mut m, DELETE_FPL, &[id]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, FREE_FPL, &[id, block]),
        0x8002_019d
    );
    let next = fpl(&mut k, &mut c, &mut m, 0, 32, 1);
    call(&mut k, &mut c, &mut m, TRY_FPL, &[next, OUT + 4]);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), block);
}

#[test]
fn fpl_validation_rejects_overflow_invalid_alignment_and_bad_output_pointers() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(fpl(&mut k, &mut c, &mut m, 0, 0, 1), 0x8002_01b7);
    assert_eq!(fpl(&mut k, &mut c, &mut m, 0, u32::MAX, 2), 0x8002_01b7);
    assert_eq!(fpl(&mut k, &mut c, &mut m, 0x200, 4, 1), 0x8002_0191);
    m.write_u32(INFO, 8).unwrap();
    m.write_u32(INFO + 4, 3).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            CREATE_FPL,
            &[NAME, 2, 0, 4, 1, INFO]
        ),
        0x8002_00d2
    );
    let id = fpl(&mut k, &mut c, &mut m, 0, 4, 1);
    for out in [0, OUT + 1, 0x0a00_0000] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, TRY_FPL, &[id, out]),
            0x8002_00d3
        );
    }
    assert_eq!(call(&mut k, &mut c, &mut m, TRY_FPL, &[id, OUT]), 0);
}

#[test]
fn unimplemented_callback_pool_wait_remains_explicitly_unsupported() {
    assert!(!Kernel::supports(&Import {
        library: "ThreadManForUser".into(),
        nid: 0xe728_2cb6,
        stub: ENTRY
    }));
}
