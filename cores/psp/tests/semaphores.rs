use psp::kernel::{Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const INFO: u32 = ENTRY + 0x1200;
const CREATE: u32 = 0xd6da_4ba1;
const SIGNAL: u32 = 0x3f53_e640;
const WAIT: u32 = 0x4e3a_1105;
const POLL: u32 = 0x58b1_f937;
const REFER: u32 = 0xbc6f_ebc5;
const ILLEGAL_COUNT: u32 = 0x8002_01bd;
const SEMA_ZERO: u32 = 0x8002_01ad;
const SEMA_OVF: u32 = 0x8002_01ae;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"create\0").unwrap();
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

fn create(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, attr: u32, initial: i32, maximum: i32) -> u32 {
    let id = call(k, c, m, CREATE, &[NAME, attr, initial as u32, maximum as u32, 0]);
    assert!((0x100..0x8000_0000).contains(&id), "{id:#x}");
    id
}

/// (attr, init, current, max, waiting) as ReferSemaStatus gives them.
fn refer(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> (u32, i32, i32, i32, u32) {
    m.write_u32(INFO, 56).unwrap();
    assert_eq!(call(k, c, m, REFER, &[id, INFO]), 0);
    let word = |offset| m.read_u32(INFO + offset).unwrap();
    (word(36), word(40) as i32, word(44) as i32, word(48) as i32, word(52))
}

fn worker(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = call(k, c, m, 0x446d_8de6, &[NAME, ENTRY + 0x100, priority, 0x1000, 0, 0]);
    call(k, c, m, 0xf475_845d, &[id, 0, 0]);
    assert_eq!(k.current_thread(), id);
    id
}

#[test]
fn creation_takes_any_counts_and_checks_only_the_name_and_the_attributes() {
    // pspautotests threads/semaphores/create.expected.
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, CREATE, &[0, 0, 0, 2, 0]), 0x8002_0001);
    for attr in [0x1, 0x100, 0x1ff] {
        let id = create(&mut k, &mut c, &mut m, attr, 0, 2);
        assert_eq!(refer(&mut k, &mut c, &mut m, id), (attr, 0, 0, 2, 0));
    }
    for attr in [0x200, 0x400, 0x8000, 0x10000] {
        assert_eq!(call(&mut k, &mut c, &mut m, CREATE, &[NAME, attr, 0, 2, 0]), 0x8002_0191, "{attr:#x}");
    }
    for (initial, maximum) in [(-1, 2), (1, 2), (3, 2), (0, -1), (65537, 0), (0, 65537)] {
        let id = create(&mut k, &mut c, &mut m, 0, initial, maximum);
        assert_eq!(refer(&mut k, &mut c, &mut m, id), (0, initial, initial, maximum, 0));
    }
}

#[test]
fn counts_must_be_positive_and_a_signal_may_not_pass_the_maximum_counting_the_waiting_threads() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0, 0, 1);
    assert_eq!(call(&mut k, &mut c, &mut m, SIGNAL, &[id, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, SIGNAL, &[id, 1]), SEMA_OVF);
    assert_eq!(call(&mut k, &mut c, &mut m, POLL, &[id, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, POLL, &[id, 1]), SEMA_ZERO);
    assert_eq!(call(&mut k, &mut c, &mut m, POLL, &[id, 0]), ILLEGAL_COUNT);
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT, &[id, 0, 0]), ILLEGAL_COUNT);
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT, &[0x1234, 0, 0]), ILLEGAL_COUNT, "the count is checked first");
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT, &[id, 2, 0]), ILLEGAL_COUNT, "more than the maximum");
    assert_eq!(call(&mut k, &mut c, &mut m, POLL, &[id, 2]), SEMA_ZERO, "a poll does not check the maximum");
    let waiter = worker(&mut k, &mut c, &mut m, 0x10);
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT, &[id, 1, 0]), 0);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(refer(&mut k, &mut c, &mut m, id).4, 1);
    // 0 + 2 - 1 waiting = 1: within the maximum. The waiter takes one and one is left.
    assert_eq!(call(&mut k, &mut c, &mut m, SIGNAL, &[id, 2]), 0);
    assert_eq!(k.current_thread(), waiter);
    assert_eq!(refer(&mut k, &mut c, &mut m, id), (0, 0, 1, 1, 0));
}

#[test]
fn a_count_free_for_a_later_caller_waits_behind_a_thread_already_waiting() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0, 0, 5);
    let first = worker(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, WAIT, &[id, 3, 0]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, SIGNAL, &[id, 2]), 0);
    assert!(matches!(k.threads().find(|t| t.id == first).unwrap().state, ThreadState::WaitingSema { .. }));
    assert_eq!(call(&mut k, &mut c, &mut m, POLL, &[id, 1]), SEMA_ZERO, "the first waiter is owed the count");
    assert_eq!(call(&mut k, &mut c, &mut m, SIGNAL, &[id, 1]), 0);
    assert_eq!(k.current_thread(), first);
    assert_eq!(refer(&mut k, &mut c, &mut m, id), (0, 0, 0, 5, 0));
}
