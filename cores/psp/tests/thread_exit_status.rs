//! Values cross-checked against the PSP hardware lifecycle test:
//! https://github.com/hrydgard/pspautotests/blob/master/tests/threads/threads/exitstatus.c
//! https://github.com/hrydgard/pspautotests/blob/master/tests/threads/threads/exitstatus.expected

use psp::kernel::{Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const EXIT_STATUS: u32 = 0x3b18_3e26;
const UNKNOWN: u32 = 0x8002_0198;
const ACTIVE: u32 = 0x8002_01a4;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"exit-status\0").unwrap();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x2000,
            flags: 7,
        }],
        0,
    )
    .unwrap();
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    k.invoke(
        &Import {
            library: "ThreadManForUser".into(),
            nid,
            stub: ENTRY + 0x200,
        },
        c,
        m,
    )
    .unwrap();
    c.r[2]
}

fn create(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = call(
        k,
        c,
        m,
        0x446d_8de6,
        &[NAME, ENTRY + 0x400, priority, 0x800, 0, 0],
    );
    assert!(id > 1 && id < 0x8000_0000);
    id
}

#[test]
fn hardware_exit_status_values_distinguish_uid_zero_created_ready_waiting_and_finished() {
    let (mut k, mut c, mut m) = setup();
    let current = k.current_thread();
    let created = create(&mut k, &mut c, &mut m, 0x40);
    let ready = create(&mut k, &mut c, &mut m, 0x40);
    call(&mut k, &mut c, &mut m, 0xf475_845d, &[ready, 0, 0]);
    let sleeping = create(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, 0xf475_845d, &[sleeping, 0, 0]);
    assert_eq!(k.current_thread(), sleeping);
    call(&mut k, &mut c, &mut m, 0x9ace_131e, &[]);
    assert_eq!(k.current_thread(), current);
    let waiting = create(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, 0xf475_845d, &[waiting, 0, 0]);
    call(&mut k, &mut c, &mut m, 0x278c_0df5, &[current, 0]);
    assert_eq!(k.current_thread(), current);
    let finished = create(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, 0xf475_845d, &[finished, 0, 0]);
    c.r[2] = 0;
    k.handle_return(&mut c, &mut m).unwrap();
    let deleted = create(&mut k, &mut c, &mut m, 0x40);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x9fa0_3cd3, &[deleted]), 0);
    for (id, expected) in [
        (u32::MAX, UNKNOWN),
        (0, UNKNOWN),
        (0xdead_beef, UNKNOWN),
        (created, 0x8002_01a2),
        (ready, ACTIVE),
        (sleeping, ACTIVE),
        (waiting, ACTIVE),
        (finished, 0),
        (deleted, UNKNOWN),
        (current, ACTIVE),
    ] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, EXIT_STATUS, &[id]),
            expected,
            "uid={id:08x}"
        );
        assert_eq!(k.current_thread(), current);
    }
    assert_eq!(
        k.threads().find(|thread| thread.id == ready).unwrap().state,
        ThreadState::Ready
    );
}

#[test]
fn exit_status_preserves_all_guest_return_bits_and_deleting_the_thread_retires_the_uid() {
    for exit in [0, 0x1234_5678, 0x8000_0001, u32::MAX] {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m, 0x10);
        call(&mut k, &mut c, &mut m, 0xf475_845d, &[id, 0, 0]);
        call(&mut k, &mut c, &mut m, 0xaa73_c935, &[exit]);
        assert_eq!(k.current_thread(), 1);
        assert_eq!(call(&mut k, &mut c, &mut m, EXIT_STATUS, &[id]), exit);
        assert_eq!(call(&mut k, &mut c, &mut m, EXIT_STATUS, &[id]), exit);
        assert_eq!(call(&mut k, &mut c, &mut m, 0x9fa0_3cd3, &[id]), 0);
        assert_eq!(call(&mut k, &mut c, &mut m, EXIT_STATUS, &[id]), UNKNOWN);
    }
}

#[test]
fn exit_status_rejects_other_object_uids_and_does_not_access_unused_pointer_arguments() {
    let (mut k, mut c, mut m) = setup();
    let semaphore = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 0, 1, 0]);
    assert!(semaphore < 0x8000_0000);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            EXIT_STATUS,
            &[semaphore, 0xffff_ffff, 0xffff_ffff]
        ),
        UNKNOWN
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            EXIT_STATUS,
            &[1, 0xffff_ffff, 0xffff_ffff]
        ),
        ACTIVE
    );
    assert_eq!(m.read(NAME, 12).unwrap(), b"exit-status\0");
}
