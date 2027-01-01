use psp::kernel::{Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const OUT: u32 = ENTRY + 0x1100;
const INFO: u32 = ENTRY + 0x1200;
const TIMER: u32 = ENTRY + 0x1300;
const PACKETS: u32 = ENTRY + 0x2000;
const CREATE: u32 = 0x8125_221d;
const DELETE: u32 = 0x8625_5ada;
const SEND: u32 = 0xe9b3_061e;
const RECEIVE: u32 = 0x1826_0574;
const POLL: u32 = 0x0d81_716a;
const CANCEL: u32 = 0x87d4_dd36;
const REFER: u32 = 0xa8e8_c846;
const NO_MESSAGE: u32 = 0x8002_01b2;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"message-box\0").unwrap();
    let segment = LoadedSegment { address: ENTRY, size: 0x4000, flags: 7 };
    let kernel = Kernel::boot(&mut cpu, &mut memory, &[segment], ENTRY).unwrap();
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: "ThreadManForUser".into(), nid, stub: ENTRY };
    assert!(Kernel::supports(&import), "{nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

fn mbx(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, attr: u32) -> u32 {
    let id = call(k, c, m, CREATE, &[NAME, attr, 0]);
    assert!((0x100..0x8000_0000).contains(&id), "{id:#x}");
    id
}

/// A packet with a priority byte, its link left as garbage for the kernel to set.
fn packet(m: &mut Memory, index: u32, priority: u8) -> u32 {
    let address = PACKETS + index * 0x10;
    m.write_u32(address, 0xdead_beef).unwrap();
    m.write_u8(address + 4, priority).unwrap();
    address
}

fn worker(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = call(k, c, m, 0x446d_8de6, &[NAME, ENTRY + 0x100, priority, 0x1000, 0, 0]);
    call(k, c, m, 0xf475_845d, &[id, 0, 0]);
    id
}

/// (waiting threads, messages, head).
fn info(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> (u32, u32, u32) {
    m.write_u32(INFO, 52).unwrap();
    assert_eq!(call(k, c, m, REFER, &[id, INFO]), 0);
    assert_eq!(m.read_copy(INFO + 4, 12).unwrap(), b"message-box\0");
    (m.read_u32(INFO + 40).unwrap(), m.read_u32(INFO + 44).unwrap(), m.read_u32(INFO + 48).unwrap())
}

fn poll(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> Option<u32> {
    match call(k, c, m, POLL, &[id, OUT]) {
        0 => Some(m.read_u32(OUT).unwrap()),
        NO_MESSAGE => None,
        error => panic!("{error:#x}"),
    }
}

#[test]
fn packets_queue_in_a_ring_through_their_first_word_and_come_out_in_the_order_sent() {
    let (mut k, mut c, mut m) = setup();
    let id = mbx(&mut k, &mut c, &mut m, 0);
    assert_eq!(poll(&mut k, &mut c, &mut m, id), None);
    let packets: Vec<_> = (0..3).map(|i| packet(&mut m, i, 0)).collect();
    for &p in &packets {
        assert_eq!(call(&mut k, &mut c, &mut m, SEND, &[id, p]), 0);
    }
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0, 3, packets[0]));
    // The ring: each packet links to the next, the last back to the first.
    for (i, &p) in packets.iter().enumerate() {
        assert_eq!(m.read_u32(p).unwrap(), packets[(i + 1) % 3]);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, SEND, &[id, packets[1]]), 0x8002_01c9, "already queued");
    assert_eq!(call(&mut k, &mut c, &mut m, SEND, &[id, 0]), u32::MAX, "no packet");
    assert_eq!(poll(&mut k, &mut c, &mut m, id), Some(packets[0]));
    assert_eq!(m.read_u32(packets[2]).unwrap(), packets[1], "the last packet now links to the new head");
    assert_eq!(call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT, 0]), 0, "a queued packet does not block");
    assert_eq!(m.read_u32(OUT).unwrap(), packets[1]);
    assert_eq!(poll(&mut k, &mut c, &mut m, id), Some(packets[2]));
    assert_eq!(poll(&mut k, &mut c, &mut m, id), None);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0, 0, 0));
}

#[test]
fn a_message_priority_box_keeps_packets_by_their_priority_byte_and_equal_ones_in_order() {
    let (mut k, mut c, mut m) = setup();
    let id = mbx(&mut k, &mut c, &mut m, 0x400);
    let sent = [(0, 5), (1, 1), (2, 3), (3, 1), (4, 9), (5, 0)];
    for (index, priority) in sent {
        let p = packet(&mut m, index, priority);
        assert_eq!(call(&mut k, &mut c, &mut m, SEND, &[id, p]), 0);
    }
    let order: Vec<_> = std::iter::from_fn(|| poll(&mut k, &mut c, &mut m, id)).map(|p| (p - PACKETS) / 0x10).collect();
    assert_eq!(order, [5, 1, 3, 2, 0, 4]);
}

#[test]
fn a_waiting_receiver_gets_the_next_packet_directly_and_priority_boxes_wake_the_highest_thread_first() {
    for attr in [0, 0x100] {
        let (mut k, mut c, mut m) = setup();
        let id = mbx(&mut k, &mut c, &mut m, attr);
        let first = worker(&mut k, &mut c, &mut m, 0x10);
        assert_eq!(k.current_thread(), first);
        call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT, 0]);
        let second = worker(&mut k, &mut c, &mut m, 0x08);
        call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT + 4, 0]);
        assert_eq!(k.current_thread(), 1);
        let waiting = |k: &Kernel, thread| {
            matches!(k.threads().find(|t| t.id == thread).unwrap().state, ThreadState::WaitingMbx { .. })
        };
        assert!(waiting(&k, first) && waiting(&k, second));
        assert_eq!(info(&mut k, &mut c, &mut m, id).0, 2);
        let p = packet(&mut m, 0, 0);
        call(&mut k, &mut c, &mut m, SEND, &[id, p]);
        let (woken, out) = if attr == 0 { (first, OUT) } else { (second, OUT + 4) };
        assert_eq!(k.current_thread(), woken);
        assert_eq!(c.r[2], 0);
        assert_eq!(m.read_u32(out).unwrap(), p);
        assert_eq!(m.read_u32(p).unwrap(), 0xdead_beef, "a packet handed over is never linked");
        assert_eq!(info(&mut k, &mut c, &mut m, id), (1, 0, 0));
    }
}

#[test]
fn a_receive_times_out_with_the_timer_spent_or_at_once_with_a_zero_timer() {
    let (mut k, mut c, mut m) = setup();
    let id = mbx(&mut k, &mut c, &mut m, 0);
    m.write_u32(TIMER, 0).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT, TIMER]), 0x8002_01a8);
    let waiter = worker(&mut k, &mut c, &mut m, 0x10);
    m.write_u32(OUT, 0xfeed_beef).unwrap();
    m.write_u32(TIMER, 75).unwrap();
    call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT, TIMER]);
    assert_eq!(k.current_thread(), 1);
    k.clock_us += 75;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), waiter);
    assert_eq!(c.r[2], 0x8002_01a8);
    assert_eq!((m.read_u32(OUT).unwrap(), m.read_u32(TIMER).unwrap()), (0xfeed_beef, 0));
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0, 0, 0));
    // A packet sent after the timeout queues for the next receiver.
    let p = packet(&mut m, 0, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, SEND, &[id, p]), 0);
    assert_eq!(info(&mut k, &mut c, &mut m, id), (0, 1, p));
}

#[test]
fn cancel_and_delete_wake_the_receivers_and_a_deleted_box_is_unknown() {
    for (operation, result) in [(CANCEL, 0x8002_01a9), (DELETE, 0x8002_01b5)] {
        let (mut k, mut c, mut m) = setup();
        let id = mbx(&mut k, &mut c, &mut m, 0);
        let waiter = worker(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, RECEIVE, &[id, OUT, 0]);
        assert_eq!(k.current_thread(), 1);
        m.write_u32(OUT + 8, 0).unwrap();
        call(&mut k, &mut c, &mut m, operation, &[id, OUT + 8]);
        assert_eq!(k.current_thread(), waiter);
        assert_eq!(c.r[2], result);
        if operation == CANCEL {
            assert_eq!(m.read_u32(OUT + 8).unwrap(), 1);
            assert_eq!(info(&mut k, &mut c, &mut m, id), (0, 0, 0));
        } else {
            assert_eq!(call(&mut k, &mut c, &mut m, POLL, &[id, OUT]), 0x8002_019b);
        }
    }
}

#[test]
fn creation_checks_the_name_and_the_attributes() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, CREATE, &[0, 0, 0]), 0x8002_0001);
    for attr in [0x200, 0x800, 0x1000] {
        assert_eq!(call(&mut k, &mut c, &mut m, CREATE, &[NAME, attr, 0]), 0x8002_0191, "{attr:#x}");
    }
    mbx(&mut k, &mut c, &mut m, 0x5ff);
    assert_eq!(call(&mut k, &mut c, &mut m, SEND, &[0x1234_5678, PACKETS]), 0x8002_019b);
}
