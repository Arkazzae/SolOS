use psp::kernel::{CALLBACK_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const DATA: u32 = ENTRY + 0x1100;
const OUT: u32 = ENTRY + 0x1200;
const INFO: u32 = ENTRY + 0x1300;
const COUNT: u32 = ENTRY + 0x1400;
const TIMER: u32 = ENTRY + 0x1500;
const CREATE: u32 = 0x7c0d_c2a0;
const DELETE: u32 = 0xf0b7_da1c;
const SEND: u32 = 0x876d_bfad;
const SEND_CB: u32 = 0x7c41_f2c2;
const TRY_SEND: u32 = 0x884c_9f90;
const RECEIVE: u32 = 0x7482_9b76;
const RECEIVE_CB: u32 = 0xfbfa_697d;
const TRY_RECEIVE: u32 = 0xdf52_098f;
const CANCEL: u32 = 0x349b_864d;
const REFER: u32 = 0x33be_4024;
const UNKNOWN: u32 = 0x8002_019e;
const ADDRESS: u32 = 0x8002_00d3;
const FULL: u32 = 0x8002_01b3;
const EMPTY: u32 = 0x8002_01b4;
const TIMEOUT: u32 = 0x8002_01a8;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"message-pipe\0").unwrap();
    memory.load(DATA, b"msg1msg2msg3abcdefgh").unwrap();
    memory.fill(OUT, 256, 0xcc).unwrap();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x4000,
            flags: 7,
        }],
        ENTRY + 0x2000,
    )
    .unwrap();
    (kernel, cpu, memory)
}
fn invoke(
    k: &mut Kernel,
    c: &mut Cpu,
    m: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}
fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    invoke(k, c, m, "ThreadManForUser", nid, args)
}
fn pipe(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, attr: u32, size: u32) -> u32 {
    let id = call(k, c, m, CREATE, &[NAME, 2, attr, size, 0]);
    assert!((0x100..0x8000_0000).contains(&id), "{id:08x}");
    id
}
fn info(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> [u32; 5] {
    m.write_u32(INFO, 56).unwrap();
    assert_eq!(call(k, c, m, REFER, &[id, INFO]), 0);
    std::array::from_fn(|i| m.read_u32(INFO + 36 + i as u32 * 4).unwrap())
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
fn state(k: &Kernel, id: u32) -> ThreadState {
    k.threads()
        .find(|t| t.id == id)
        .unwrap()
        .effective_wait_state()
        .clone()
}
#[test]
fn creation_and_status_match_hardware_attributes_sizes_names_and_options() {
    let (mut k, mut c, mut m) = setup();
    for attr in [0, 1, 0x100, 0x1000, 0x4000, 0x51ff] {
        m.write_u32(INFO, u32::MAX).unwrap();
        let id = call(&mut k, &mut c, &mut m, CREATE, &[NAME, 2, attr, 0x31, INFO]);
        assert!((0x100..0x8000_0000).contains(&id));
        assert_eq!(info(&mut k, &mut c, &mut m, id), [attr, 0x31, 0x31, 0, 0]);
        assert_eq!(call(&mut k, &mut c, &mut m, DELETE, &[id]), 0);
    }
    for attr in [0x200, 0x300, 0x400, 0x800, 0x2000, 0x8000, u32::MAX] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, CREATE, &[NAME, 2, attr, 0, 0]),
            0x8002_0191
        );
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE, &[0, 2, 0, 0, 0]),
        0x8002_0190
    );
    for (partition, error) in [
        (0, 0x8002_00d2),
        (1, 0x8002_00d1),
        (3, 0x8002_00d1),
        (4, 0x8002_00d1),
        (5, 0x8002_0002),
        (7, 0x8002_00d2),
        (u32::MAX, 0x8002_00d2),
    ] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, CREATE, &[NAME, partition, 0, 0, 0]),
            error
        );
    }
    m.load(NAME, b"123456789012345678901234567890123456789\0")
        .unwrap();
    let a = pipe(&mut k, &mut c, &mut m, 0, 0);
    let b = call(&mut k, &mut c, &mut m, CREATE, &[NAME, 6, 0, 0, 0]);
    assert_ne!(a, b);
    info(&mut k, &mut c, &mut m, a);
    assert_eq!(
        m.read(INFO + 4, 32).unwrap(),
        b"1234567890123456789012345678901\0"
    );
    m.write_u32(INFO, 0).unwrap();
    m.write_u32(INFO + 4, 0xfeed_beef).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, REFER, &[a, INFO]), 0);
    assert_eq!(m.read_u32(INFO + 4).unwrap(), 0xfeed_beef);
}

#[test]
fn real_ram_reservations_are_bounded_and_released_on_delete() {
    let (mut k, mut c, mut m) = setup();
    let before = invoke(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xf919_f628,
        &[],
    );
    let a = pipe(&mut k, &mut c, &mut m, 0, 1);
    assert_eq!(
        invoke(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        before - 256
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE, &[NAME, 2, 0, u32::MAX, 0]),
        0x8002_0190
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            CREATE,
            &[NAME, 2, 0, 64 * 1024 * 1024, 0]
        ),
        0x8002_0190
    );
    call(&mut k, &mut c, &mut m, DELETE, &[a]);
    assert_eq!(
        invoke(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        before
    );
    let zero = pipe(&mut k, &mut c, &mut m, 0, 0);
    assert_eq!(
        invoke(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        before
    );
    call(&mut k, &mut c, &mut m, DELETE, &[zero]);
}

#[test]
fn buffered_full_asap_poll_and_zero_size_results_match_vectors() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    m.write_u32(COUNT, 0x1337).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 4, 0, COUNT]),
        EMPTY
    );
    assert_eq!(m.read_u32(COUNT).unwrap(), 0x1337);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 3, 0, COUNT]),
        0
    );
    assert_eq!(m.read_u32(COUNT).unwrap(), 3);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            TRY_SEND,
            &[id, DATA + 3, 3, 1, COUNT]
        ),
        0
    );
    assert_eq!(m.read_u32(COUNT).unwrap(), 1);
    assert_eq!(info(&mut k, &mut c, &mut m, id), [0, 4, 0, 0, 0]);
    m.write_u32(COUNT, 0x1337).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 1, 0, COUNT]),
        FULL
    );
    assert_eq!(m.read_u32(COUNT).unwrap(), 0x1337);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            TRY_RECEIVE,
            &[id, OUT + 1, 4, 0, COUNT]
        ),
        0
    );
    assert_eq!(m.read(OUT + 1, 4).unwrap(), b"msg1");
    for nid in [TRY_SEND, TRY_RECEIVE, SEND, RECEIVE] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[id, 0, 0, 0, COUNT, 0]),
            0
        );
        assert_eq!(m.read_u32(COUNT).unwrap(), 0);
    }
}

#[test]
fn invalid_pointers_sizes_and_modes_do_not_change_data_or_results() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    for (args, error) in [
        ([id, DATA, 5, 0, COUNT, 0], 0x8002_01bc),
        ([id, DATA, u32::MAX, 0, COUNT, 0], ADDRESS),
        ([id, DATA, 1, 2, COUNT, 0], 0x8002_0195),
        ([id, 0, 1, 0, COUNT, 0], ADDRESS),
        ([id, 0x09ff_fffe, 4, 0, COUNT, 0], ADDRESS),
        ([id, DATA, 1, 0, COUNT + 1, 0], ADDRESS),
        ([id, DATA, 1, 0, COUNT, 0x0a00_0000], ADDRESS),
    ] {
        m.write_u32(COUNT, 0xfeed_beef).unwrap();
        assert_eq!(call(&mut k, &mut c, &mut m, SEND, &args), error);
        assert_eq!(m.read_u32(COUNT).unwrap(), 0xfeed_beef);
        assert_eq!(info(&mut k, &mut c, &mut m, id)[2], 4);
    }
    for nid in [DELETE, CANCEL, REFER, SEND, RECEIVE, TRY_SEND, TRY_RECEIVE] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[99, DATA, 1, 0, COUNT, 0]),
            UNKNOWN
        );
    }
}

#[test]
fn unbuffered_asap_poll_failure_writes_zero_and_full_failure_preserves_result() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 0);
    for nid in [TRY_SEND, TRY_RECEIVE] {
        for mode in [0, 1] {
            m.write_u32(COUNT, 0x1337).unwrap();
            assert_eq!(
                call(&mut k, &mut c, &mut m, nid, &[id, DATA, 1, mode, COUNT]),
                if nid == TRY_SEND { FULL } else { EMPTY }
            );
            assert_eq!(
                m.read_u32(COUNT).unwrap(),
                if mode == 0 { 0x1337 } else { 0 }
            );
        }
    }
}

#[test]
fn zero_buffer_rendezvous_keeps_partial_peer_progress_until_complete() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 0);
    let receiver = worker(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT, 4, 0, COUNT, 0]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            TRY_SEND,
            &[id, DATA, 2, 0, COUNT + 4]
        ),
        0
    );
    assert_eq!(
        state(&k, receiver),
        ThreadState::WaitingMsgPipe { id, send: false }
    );
    assert_eq!(m.read_u32(COUNT).unwrap(), 2);
    assert_eq!(m.read(OUT, 2).unwrap(), b"ms");
    call(
        &mut k,
        &mut c,
        &mut m,
        TRY_SEND,
        &[id, DATA + 2, 2, 0, COUNT + 4],
    );
    assert_eq!(k.current_thread(), receiver);
    assert_eq!(m.read_u32(COUNT).unwrap(), 4);
    assert_eq!(m.read(OUT, 4).unwrap(), b"msg1");
    assert_eq!(c.r[2], 0);
}

#[test]
fn independent_fifo_and_receive_priority_queues_preserve_the_byte_stream() {
    for (attr, order) in [(0, [0, 1, 2]), (0x1000, [2, 1, 0])] {
        let (mut k, mut c, mut m) = setup();
        let id = pipe(&mut k, &mut c, &mut m, attr, 4);
        for i in 0..3 {
            worker(&mut k, &mut c, &mut m, 0x13 - i);
            call(
                &mut k,
                &mut c,
                &mut m,
                RECEIVE,
                &[id, OUT + i * 16, 4, 0, COUNT + i * 4, 0],
            );
            assert_eq!(k.current_thread(), 1);
        }
        assert_eq!(info(&mut k, &mut c, &mut m, id)[4], 3);
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 3, 0, 0]);
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA + 3, 3, 0, 0]);
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA + 6, 3, 0, 0]);
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA + 9, 3, 0, 0]);
        for (chunk, index) in order.into_iter().enumerate() {
            assert_eq!(
                m.read(OUT + index * 16, 4).unwrap(),
                &b"msg1msg2msg3"[chunk * 4..chunk * 4 + 4]
            );
        }
    }
}

#[test]
fn waiting_receive_timeout_preserves_partial_bytes_and_removes_its_queue_entry() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    let receiver = worker(&mut k, &mut c, &mut m, 0x10);
    m.write_u32(TIMER, 100).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        RECEIVE,
        &[id, OUT, 4, 0, COUNT, TIMER],
    );
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 2, 0, 0]);
    assert_eq!(m.read_u32(COUNT).unwrap(), 2);
    k.clock_us = 100;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), receiver);
    assert_eq!(c.r[2], TIMEOUT);
    assert_eq!(m.read(OUT, 2).unwrap(), b"ms");
    assert_eq!(m.read_u32(COUNT).unwrap(), 2);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    assert_eq!(info(&mut k, &mut c, &mut m, id)[4], 0);
}

#[test]
fn queued_full_sender_can_make_partial_progress_then_time_out() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 3);
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 2, 0, 0]);
    let sender = worker(&mut k, &mut c, &mut m, 0x10);
    m.write_u32(TIMER, 100).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND,
        &[id, DATA + 4, 3, 0, COUNT, TIMER],
    );
    assert_eq!(k.current_thread(), 1);
    assert_eq!(m.read_u32(COUNT).unwrap(), 0);
    call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 1, 0, 0]);
    assert_eq!(m.read_u32(COUNT).unwrap(), 2);
    k.clock_us = 100;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), sender);
    assert_eq!(c.r[2], TIMEOUT);
    assert_eq!(m.read_u32(COUNT).unwrap(), 2);
    call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT + 4, 3, 0, 0]);
    assert_eq!(m.read(OUT + 4, 3).unwrap(), b"sms");
}

#[test]
fn cancel_and_delete_wake_waiters_with_real_partial_counts_and_remaining_timeout() {
    for (nid, error) in [(CANCEL, 0x8002_01a9), (DELETE, 0x8002_01b5)] {
        let (mut k, mut c, mut m) = setup();
        let id = pipe(&mut k, &mut c, &mut m, 0, 4);
        let receiver = worker(&mut k, &mut c, &mut m, 0x10);
        m.write_u32(TIMER, 100).unwrap();
        call(
            &mut k,
            &mut c,
            &mut m,
            RECEIVE,
            &[id, OUT, 4, 0, COUNT, TIMER],
        );
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 2, 0, 0]);
        k.clock_us = 25;
        call(&mut k, &mut c, &mut m, nid, &[id, COUNT + 4, COUNT + 8]);
        assert_eq!(k.current_thread(), receiver);
        assert_eq!(c.r[2], error);
        assert_eq!(m.read_u32(COUNT).unwrap(), 2);
        assert_eq!(m.read_u32(TIMER).unwrap(), 75);
        if nid == CANCEL {
            assert_eq!(m.read_u32(COUNT + 4).unwrap(), 0);
            assert_eq!(m.read_u32(COUNT + 8).unwrap(), 1);
            assert_eq!(info(&mut k, &mut c, &mut m, id), [0, 4, 4, 0, 0]);
        } else {
            assert_eq!(call(&mut k, &mut c, &mut m, REFER, &[id, INFO]), UNKNOWN);
        }
    }
}

#[test]
fn immediate_and_scheduled_timeout_paths_are_distinct() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 0);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    for duration in [0, 1, 2] {
        m.write_u32(TIMER, duration).unwrap();
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                SEND,
                &[id, DATA, 1, 0, COUNT, TIMER]
            ),
            TIMEOUT
        );
        assert_eq!(k.current_thread(), 1);
        assert_eq!(m.read_u32(COUNT).unwrap(), 0);
    }
    m.write_u32(TIMER, 3).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND,
        &[id, DATA, 1, 0, COUNT, TIMER],
    );
    assert_eq!(k.current_thread(), other);
    k.clock_us = 3;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], TIMEOUT);
}

#[test]
fn callback_transfer_completion_preserves_live_context_and_restores_wait_result() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    let cb = call(
        &mut k,
        &mut c,
        &mut m,
        0xe81c_af8f,
        &[NAME, ENTRY + 0x200, 123],
    );
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x300);
    c.r[16] = 0xfeed_beef;
    call(
        &mut k,
        &mut c,
        &mut m,
        RECEIVE_CB,
        &[id, OUT, 4, 0, COUNT, 0],
    );
    assert_eq!(k.current_thread(), other);
    call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[cb, 456]);
    assert_eq!(c.pc, ENTRY + 0x200);
    assert_eq!(c.r[31], CALLBACK_RETURN);
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 4, 0, 0]);
    c.r[2] = 0x1234_5678;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.r[2], 0x1234_5678);
    c.r[2] = 0;
    k.handle_callback_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY + 0x300);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.r[16], 0xfeed_beef);
    assert_eq!(m.read(OUT, 4).unwrap(), b"msg1");
    assert_eq!(m.read_u32(COUNT).unwrap(), 4);
}

#[test]
fn callback_timeout_and_nested_wait_guards_do_not_clobber_callback_registers() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 0);
    let cb = call(
        &mut k,
        &mut c,
        &mut m,
        0xe81c_af8f,
        &[NAME, ENTRY + 0x200, 0],
    );
    worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(TIMER, 100).unwrap();
    c.jump(ENTRY + 0x300);
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND_CB,
        &[id, DATA, 4, 0, COUNT, TIMER],
    );
    call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[cb, 0]);
    assert_eq!(c.pc, ENTRY + 0x200);
    assert_eq!(
        call(&mut k, &mut c, &mut m, RECEIVE_CB, &[id, OUT, 1, 0, 0, 0]),
        0x8002_0064
    );
    c.r[2] = 0x9876_5432;
    k.clock_us = 100;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.r[2], 0x9876_5432);
    c.r[2] = 0;
    k.handle_callback_return(&mut c, &mut m).unwrap();
    assert_eq!(c.r[2], TIMEOUT);
    assert_eq!(c.pc, ENTRY + 0x300);
}

#[test]
fn independent_send_priority_order_matches_hardware_stream_vectors() {
    for (attr, expected) in [(0, b"msg1msg2msg3"), (0x100, b"msgsg3g2m1ms")] {
        let (mut k, mut c, mut m) = setup();
        let id = pipe(&mut k, &mut c, &mut m, attr, 4);
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 3, 0, 0]);
        for i in 0..3 {
            worker(&mut k, &mut c, &mut m, 0x13 - i);
            call(
                &mut k,
                &mut c,
                &mut m,
                SEND,
                &[id, DATA + 3 + i * 3, 3, 0, COUNT + i * 4, 0],
            );
            assert_eq!(k.current_thread(), 1);
        }
        for i in 0..3 {
            call(
                &mut k,
                &mut c,
                &mut m,
                TRY_RECEIVE,
                &[id, OUT + i * 4, 4, 0, 0],
            );
        }
        assert_eq!(m.read(OUT, 12).unwrap(), expected);
        for i in 0..3 {
            assert_eq!(m.read_u32(COUNT + i * 4).unwrap(), 3);
        }
        assert_eq!(info(&mut k, &mut c, &mut m, id), [attr, 4, 4, 0, 0]);
    }
}

#[test]
fn asap_senders_drop_unsent_remainders_in_buffered_and_rendezvous_modes() {
    // Hardware data.expected: the four size-3 sends transfer 3,1,3,1 bytes.
    for capacity in [0, 4] {
        let (mut k, mut c, mut m) = setup();
        let id = pipe(&mut k, &mut c, &mut m, 0, capacity);
        for i in 0..4 {
            let sender = worker(&mut k, &mut c, &mut m, 0x13 - i);
            call(
                &mut k,
                &mut c,
                &mut m,
                SEND,
                &[id, DATA + i * 3, 3, 1, COUNT + i * 4, 0],
            );
            if k.current_thread() == sender {
                call(&mut k, &mut c, &mut m, 0x9ace_131e, &[]);
            }
            assert_eq!(k.current_thread(), 1);
        }
        call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 4, 0, 0]);
        call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT + 4, 4, 0, 0]);
        assert_eq!(m.read(OUT, 8).unwrap(), b"msg1g2ms");
        for (i, expected) in [3, 1, 3, 1].into_iter().enumerate() {
            assert_eq!(m.read_u32(COUNT + i as u32 * 4).unwrap(), expected);
        }
        assert_eq!(
            info(&mut k, &mut c, &mut m, id),
            [0, capacity, capacity, 0, 0]
        );
    }
}

#[test]
fn a_head_sender_timeout_unblocks_a_later_sender_that_fits_the_free_space() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 2, 0, 0]);
    let head = worker(&mut k, &mut c, &mut m, 0x11);
    m.write_u32(TIMER, 10).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND,
        &[id, DATA + 2, 3, 0, COUNT, TIMER],
    );
    let follower = worker(&mut k, &mut c, &mut m, 0x12);
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND,
        &[id, DATA + 4, 2, 0, COUNT + 4, 0],
    );
    assert_eq!(info(&mut k, &mut c, &mut m, id)[3], 2);
    k.clock_us = 10;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), head);
    assert_eq!(c.r[2], TIMEOUT);
    let thread = k.threads().find(|t| t.id == follower).unwrap();
    assert_eq!(thread.state, ThreadState::Ready);
    assert_eq!(thread.cpu.r[2], 0);
    assert_eq!(m.read_u32(COUNT + 4).unwrap(), 2);
    assert_eq!(info(&mut k, &mut c, &mut m, id)[3], 0);
    call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 4, 0, 0]);
    assert_eq!(m.read(OUT, 4).unwrap(), b"msms");
}

#[test]
fn cancel_validates_both_output_words_before_clearing_buffered_data() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 4, 0, 0]);
    m.write_u32(COUNT, 0xfeed_beef).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, CANCEL, &[id, COUNT, 0x0a00_0000]),
        ADDRESS
    );
    assert_eq!(m.read_u32(COUNT).unwrap(), 0xfeed_beef);
    assert_eq!(info(&mut k, &mut c, &mut m, id)[2], 0);
    call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 4, 0, 0]);
    assert_eq!(m.read(OUT, 4).unwrap(), b"msg1");
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 4, 0, 0]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, CANCEL, &[id, COUNT, COUNT + 4]),
        0
    );
    assert_eq!(info(&mut k, &mut c, &mut m, id)[2], 4);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 1, 0, 0]),
        EMPTY
    );
}

#[test]
fn transfer_reads_logical_bytes_across_a_vram_mirror() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 6);
    let address = 0x041f_fffe;
    m.load(address, b"mirror").unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            TRY_SEND,
            &[id, address, 6, 0, COUNT]
        ),
        0
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 6, 0, COUNT]),
        0
    );
    assert_eq!(m.read(OUT, 6).unwrap(), b"mirror");
}

#[test]
fn interrupt_context_rejects_blocking_apis_but_allows_try_transfers() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    let handler = ENTRY + 0x200;
    assert_eq!(
        invoke(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xca04_a2b9,
            &[30, 0, handler, 0]
        ),
        0
    );
    assert_eq!(
        invoke(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xfb8e_22ec,
            &[30, 0]
        ),
        0
    );
    let deadline = psp::devices::Devices::next_vblank(k.clock_us);
    k.advance_cycles(((deadline - k.clock_us) * 222) as u32);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, handler);
    for nid in [SEND, SEND_CB, RECEIVE, RECEIVE_CB] {
        // Initial pointer/mode checks belong to the MsgPipe service, before
        // its ISR check. Suspended dispatch must not intercept this ordering.
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[id, 0, 1, 0, COUNT, 0]),
            0x8002_00d3
        );
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[id, DATA, 1, 2, COUNT, 0]),
            0x8002_0195
        );
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[id, DATA, 1, 0, COUNT, 0]),
            0x8002_0064
        );
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE, &[NAME, 2, 0, 4, 0]),
        0x8002_0064
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 4, 0, COUNT]),
        0
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, TRY_RECEIVE, &[id, OUT, 4, 0, COUNT]),
        0
    );
    assert_eq!(m.read(OUT, 4).unwrap(), b"msg1");
}

#[test]
fn a_completed_callback_variant_still_dispatches_an_already_pending_callback() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    let cb = call(
        &mut k,
        &mut c,
        &mut m,
        0xe81c_af8f,
        &[NAME, ENTRY + 0x200, 123],
    );
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 4, 0, 0]);
    call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[cb, 456]);
    c.jump(ENTRY + 0x304);
    call(
        &mut k,
        &mut c,
        &mut m,
        RECEIVE_CB,
        &[id, OUT, 4, 0, COUNT, 0],
    );
    assert_eq!(c.pc, ENTRY + 0x200);
    assert_eq!(&c.r[4..7], &[1, 456, 123]);
    assert_eq!(m.read(OUT, 4).unwrap(), b"msg1");
    assert_eq!(m.read_u32(COUNT).unwrap(), 4);
    c.r[2] = 0;
    k.handle_callback_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY + 0x304);
    assert_eq!(c.r[2], 0);
    assert_eq!(k.threads().next().unwrap().state, ThreadState::Running);
}

#[test]
fn exiting_a_callback_owner_removes_its_head_wait_and_allows_the_next_sender_to_progress() {
    let (mut k, mut c, mut m) = setup();
    let id = pipe(&mut k, &mut c, &mut m, 0, 4);
    call(&mut k, &mut c, &mut m, TRY_SEND, &[id, DATA, 2, 0, 0]);
    let head = worker(&mut k, &mut c, &mut m, 0x11);
    let callback = call(
        &mut k,
        &mut c,
        &mut m,
        0xe81c_af8f,
        &[NAME, ENTRY + 0x200, 0],
    );
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND_CB,
        &[id, DATA + 2, 3, 0, COUNT, 0],
    );
    let follower = worker(&mut k, &mut c, &mut m, 0x12);
    call(
        &mut k,
        &mut c,
        &mut m,
        SEND,
        &[id, DATA + 4, 2, 0, COUNT + 4, 0],
    );
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[callback, 0]);
    assert_eq!(k.current_thread(), head);
    assert_eq!(c.pc, ENTRY + 0x200);
    k.handle_return(&mut c, &mut m).unwrap();
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(state(&k, head), ThreadState::Exited);
    assert_eq!(k.current_thread(), follower);
    assert_eq!(c.r[2], 0);
    assert_eq!(m.read_u32(COUNT).unwrap(), 0);
    assert_eq!(m.read_u32(COUNT + 4).unwrap(), 2);
}

#[test]
fn creating_1024_named_zero_buffer_pipes_matches_the_hardware_capacity_vector() {
    let (mut k, mut c, mut m) = setup();
    let mut ids = Vec::new();
    for _ in 0..1024 {
        ids.push(pipe(&mut k, &mut c, &mut m, 0, 0));
    }
    for id in ids {
        assert_eq!(call(&mut k, &mut c, &mut m, DELETE, &[id]), 0);
    }
}

#[test]
fn a_high_memory_pipe_ending_at_user_end_can_receive_its_entire_buffer() {
    let (mut k, mut c, mut m) = setup();
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, 0xaa73_c935, &[0]);
    assert_eq!(k.current_thread(), other);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x9fa0_3cd3, &[1]), 0);
    let id = pipe(&mut k, &mut c, &mut m, 0x4000, 0x100);
    let bytes: Vec<_> = (0..=255).collect();
    m.load(DATA, &bytes).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            TRY_SEND,
            &[id, DATA, 0x100, 0, COUNT]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            TRY_RECEIVE,
            &[id, OUT, 0x100, 0, COUNT]
        ),
        0
    );
    assert_eq!(m.read(OUT, 256).unwrap(), bytes);
    assert_eq!(m.read_u32(COUNT).unwrap(), 256);
}
