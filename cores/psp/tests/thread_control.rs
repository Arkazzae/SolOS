//! PSP hardware sources: pspautotests threads/threads/{terminate,threadend,stackfree}
//! and threads/scheduling/{dispatch,dispatchwake}.
use psp::kernel::{Kernel, KernelError, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = ENTRY + 0x1000;
const OUT: u32 = NAME + 0x100;
const CREATE: u32 = 0x446d_8de6;
const START: u32 = 0xf475_845d;
const TERMINATE: u32 = 0x6164_03ba;
const TERM_DELETE: u32 = 0x383f_7bcc;
const SUSPEND: u32 = 0x3ad5_8b8c;
const RESUME: u32 = 0x27e2_2ec2;
const FREE_STACK: u32 = 0x5208_9ca1;
const WAIT_END: u32 = 0x278c_0df5;
const SLEEP: u32 = 0x9ace_131e;
const EXIT_STATUS: u32 = 0x3b18_3e26;
const THREAD_TERMINATED: u32 = 0x8002_01ac;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    m.load(NAME, b"thread-control\0").unwrap();
    let k = Kernel::boot(
        &mut c,
        &mut m,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x2000,
            flags: 7,
        }],
        ENTRY,
    )
    .unwrap();
    (k, c, m)
}
fn library(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, name: &str, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: name.into(),
        nid,
        stub: ENTRY + 0x200,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    k.calls().back().unwrap().result
}
fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    library(k, c, m, "ThreadManForUser", nid, args)
}
fn create(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32, attr: u32) -> u32 {
    let id = call(
        k,
        c,
        m,
        CREATE,
        &[NAME, ENTRY + 0x400, priority, 0x1000, attr, 0],
    );
    assert!(id > 1 && id < 0x8000_0000);
    id
}

#[test]
fn terminate_hardware_uid_precedence_and_dormant_delete_distinction() {
    for deleting in [false, true] {
        let (mut k, mut c, mut m) = setup();
        let nid = if deleting { TERM_DELETE } else { TERMINATE };
        for (id, expected) in [
            (u32::MAX, 0x8002_0198),
            (0, 0x8002_0197),
            (0xdead, 0x8002_0198),
            (1, 0x8002_0197),
        ] {
            assert_eq!(call(&mut k, &mut c, &mut m, nid, &[id]), expected);
        }
        let dormant = create(&mut k, &mut c, &mut m, 0x30, 0);
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[dormant]),
            if deleting { 0 } else { 0x8002_01a2 }
        );
        assert_eq!(
            call(&mut k, &mut c, &mut m, EXIT_STATUS, &[dormant]),
            if deleting { 0x8002_0198 } else { 0x8002_01a2 }
        );
        let id = create(&mut k, &mut c, &mut m, 0x30, 0);
        call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
        assert_eq!(call(&mut k, &mut c, &mut m, nid, &[id]), 0);
        assert_eq!(
            call(&mut k, &mut c, &mut m, EXIT_STATUS, &[id]),
            if deleting {
                0x8002_0198
            } else {
                THREAD_TERMINATED
            }
        );
        assert_eq!(
            call(&mut k, &mut c, &mut m, nid, &[id]),
            if deleting { 0x8002_0198 } else { 0x8002_01a2 }
        );
    }
}

#[test]
fn terminated_thread_restarts_with_fresh_cpu_initial_priority_gp_and_arguments() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    assert_eq!(k.current_thread(), id);
    c.r[16] = 0xdead_beef;
    c.r[28] = 0xabad_1dea;
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[id, 0x30]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, TERMINATE, &[id]), 0);
    assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, 0x10);
    m.load(OUT, b"args").unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 4, OUT]), 0);
    assert_eq!(k.current_thread(), id);
    assert_eq!(c.pc, ENTRY + 0x400);
    assert_eq!(c.r[16], 0);
    assert_eq!(c.r[28], ENTRY);
    assert_eq!(c.r[4], 4);
    assert_eq!(m.read_copy(c.r[5], 4).unwrap(), b"args");
    assert_eq!(
        call(&mut k, &mut c, &mut m, EXIT_STATUS, &[id]),
        0x8002_01a4
    );
}

#[test]
fn a_512_byte_stack_takes_a_word_of_arguments_below_the_thread_area() {
    // Soulcalibur: Broken Destiny starts its movie's stop thread this way.
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE, &[NAME, ENTRY + 0x400, 0x10, 0x200, 0, 0]);
    let stack = k.threads().find(|t| t.id == id).unwrap().stack;
    assert_eq!(stack.size, 0x200);
    m.load(OUT, &[0; 0x100]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 0xd0, OUT]), 0x8002_0190, "256 + 208 + 64 > 512");
    m.load(OUT, b"argv").unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 4, OUT]), 0);
    assert_eq!(k.current_thread(), id);
    let top = stack.address + stack.size;
    assert_eq!((c.r[4], c.r[5]), (4, top - 256 - 16), "below the thread area, 16-byte aligned");
    assert_eq!(m.read_copy(c.r[5], 4).unwrap(), b"argv");
    assert_eq!(c.r[29], c.r[5] - 64, "and the 64 bytes the kernel takes");
}

#[test]
fn change_priority_hardware_zero_alias_state_and_error_precedence() {
    // Hardware vector: threads/threads/change.{c,expected}, "threads" and
    // "priority 0". A newly created/stopped target rejects even a bad range.
    let (mut k, mut c, mut m) = setup();
    let change = 0x71bc_9871;
    let id = create(&mut k, &mut c, &mut m, 0x40, 0);
    for priority in [0, 0x30, 7, 0x78, u32::MAX] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, change, &[id, priority]),
            0x8002_01a2
        );
        assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, 0x40);
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, change, &[0xdead, 7]),
        0x8002_0198
    );
    assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 0, 0]), 0);
    for priority in [1, 7, 0x78, u32::MAX] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, change, &[id, priority]),
            0x8002_0193
        );
        assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, 0x40);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, change, &[0, 0x18]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, change, &[id, 0]), 0);
    let target = k.threads().find(|t| t.id == id).unwrap();
    assert_eq!(target.priority, 0x18);
    assert_eq!(target.initial_priority, 0x40);
    assert_eq!(call(&mut k, &mut c, &mut m, change, &[0, 0]), 0);
    assert_eq!(k.threads().find(|t| t.id == 1).unwrap().priority, 0x18);
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT_END, &[id, 0]), 0);
    assert_eq!(k.current_thread(), id);
    c.r[2] = 0;
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    for priority in [0, 0x30, 7] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, change, &[id, priority]),
            0x8002_01a2
        );
    }
    assert_eq!(call(&mut k, &mut c, &mut m, 0x9fa0_3cd3, &[id]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, change, &[id, 7]), 0x8002_0198);
}

#[test]
fn ordinary_exit_and_restart_preserve_only_equal_or_worse_priority_than_caller() {
    // Hardware change.expected: caller 0x18, target initial 0x30. Better
    // priorities 8/9/17 reset to 30; equal 18 and worse 2f/31/50/77 survive.
    for priority in [8, 9, 0x17, 0x18, 0x2f, 0x31, 0x50, 0x77] {
        let (mut k, mut c, mut m) = setup();
        assert_eq!(call(&mut k, &mut c, &mut m, 0x71bc_9871, &[0, 0x18]), 0);
        let id = create(&mut k, &mut c, &mut m, 0x30, 0);
        assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 0, 0]), 0);
        assert_eq!(
            call(&mut k, &mut c, &mut m, 0x71bc_9871, &[id, priority]),
            0
        );
        if k.current_thread() == 1 {
            assert_eq!(call(&mut k, &mut c, &mut m, WAIT_END, &[id, 0]), 0);
        }
        assert_eq!(k.current_thread(), id);
        c.r[16] = 0xdead_beef;
        c.r[28] = 0xabad_1dea;
        c.r[2] = 0;
        k.handle_return(&mut c, &mut m).unwrap();
        assert_eq!(k.current_thread(), 1);
        assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, priority);
        m.load(OUT, b"args").unwrap();
        assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 4, OUT]), 0);
        let target = k.threads().find(|t| t.id == id).unwrap();
        assert_eq!(
            target.priority,
            if priority < 0x18 { 0x30 } else { priority },
            "restart of priority {priority:02x}"
        );
        assert_eq!(target.initial_priority, 0x30);
        assert_eq!(target.state, ThreadState::Ready);
        assert_eq!(call(&mut k, &mut c, &mut m, WAIT_END, &[id, 0]), 0);
        assert_eq!(k.current_thread(), id);
        assert_eq!(c.pc, ENTRY + 0x400);
        assert_eq!(c.r[16], 0);
        assert_eq!(c.r[28], ENTRY);
        assert_eq!(c.r[4], 4);
        assert_eq!(m.read_copy(c.r[5], 4).unwrap(), b"args");
    }
}

#[test]
fn termination_resets_priority_that_ordinary_exit_would_preserve() {
    // change.c changes the caller to 18 and a ready target (initial 30) to
    // priority zero (=18), then Terminate + Start reports Current=30/init=30.
    let (mut k, mut c, mut m) = setup();
    assert_eq!(call(&mut k, &mut c, &mut m, 0x71bc_9871, &[0, 0x18]), 0);
    let id = create(&mut k, &mut c, &mut m, 0x30, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 0, 0]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x71bc_9871, &[id, 0]), 0);
    assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, 0x18);
    if k.current_thread() == id {
        assert_eq!(call(&mut k, &mut c, &mut m, SLEEP, &[]), 0);
    }
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, TERMINATE, &[id]), 0);
    assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, 0x30);
    assert_eq!(call(&mut k, &mut c, &mut m, START, &[id, 0, 0]), 0);
    assert_eq!(k.threads().find(|t| t.id == id).unwrap().priority, 0x30);
    assert_eq!(k.current_thread(), 1);
}

#[test]
fn thread_end_delivers_actual_return_and_terminated_status_without_mutating_idle_timeout() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    assert_eq!(
        call(&mut k, &mut c, &mut m, WAIT_END, &[id, 0]),
        0x8002_01a2
    );
    for bad in [0, 1] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, WAIT_END, &[bad, 0]),
            0x8002_0197
        );
    }
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    c.r[2] = 5;
    k.handle_return(&mut c, &mut m).unwrap();
    m.write_u32(OUT, 500).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT_END, &[id, OUT]), 5);
    assert_eq!(m.read_u32(OUT).unwrap(), 500);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    call(&mut k, &mut c, &mut m, TERMINATE, &[id]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, WAIT_END, &[id, OUT]),
        THREAD_TERMINATED
    );
    assert_eq!(m.read_u32(OUT).unwrap(), 500);
}

#[test]
fn live_thread_end_waiters_receive_return_value_and_termination_error() {
    let (mut k, mut c, mut m) = setup();
    let target = create(&mut k, &mut c, &mut m, 0x30, 0);
    call(&mut k, &mut c, &mut m, START, &[target, 0, 0]);
    call(&mut k, &mut c, &mut m, WAIT_END, &[target, 0]);
    assert_eq!(k.current_thread(), target);
    c.r[2] = 5;
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], 5);
    let helper = create(&mut k, &mut c, &mut m, 0x40, 0);
    call(&mut k, &mut c, &mut m, START, &[helper, 0, 0]);
    call(&mut k, &mut c, &mut m, START, &[target, 0, 0]);
    call(&mut k, &mut c, &mut m, WAIT_END, &[target, 0]);
    assert_eq!(k.current_thread(), target);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(k.current_thread(), helper);
    assert_eq!(call(&mut k, &mut c, &mut m, TERMINATE, &[target]), 0);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], THREAD_TERMINATED);
}

#[test]
fn terminating_a_preempted_callback_discards_its_frame_and_delete_retires_its_uid() {
    let (mut k, mut c, mut m) = setup();
    let target = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[target, 0, 0]);
    let cb = call(
        &mut k,
        &mut c,
        &mut m,
        0xe81c_af8f,
        &[NAME, ENTRY + 0x800, 0],
    );
    call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[cb, 1]);
    call(&mut k, &mut c, &mut m, 0x349d_6d6c, &[]);
    assert_eq!(c.pc, ENTRY + 0x800);
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[target, 0x30]);
    assert_eq!(k.current_thread(), 1);
    c.jump(ENTRY + 0x900);
    c.r[16] = 0x1234_5678;
    call(&mut k, &mut c, &mut m, TERMINATE, &[target]);
    assert_eq!(c.pc, ENTRY + 0x900);
    assert_eq!(c.r[16], 0x1234_5678);
    assert_eq!(call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[cb, 2]), 0);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        k.threads().find(|t| t.id == target).unwrap().state,
        ThreadState::Exited
    );
    call(&mut k, &mut c, &mut m, 0x9fa0_3cd3, &[target]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0xc11b_a8c4, &[cb, 3]),
        0x8002_00cb
    );
}

#[test]
fn termination_removes_semaphore_queue_and_timeout_and_releases_stack_only_on_delete() {
    let (mut k, mut c, mut m) = setup();
    let sem = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 0, 1, 0]);
    let before = library(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xf919_f628,
        &[],
    );
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    let allocated = library(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xf919_f628,
        &[],
    );
    assert!(allocated < before);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    m.write_u32(OUT, 100).unwrap();
    call(&mut k, &mut c, &mut m, 0x4e3a_1105, &[sem, 1, OUT]);
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, TERMINATE, &[id]);
    assert_eq!(
        library(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        allocated
    );
    assert_eq!(call(&mut k, &mut c, &mut m, 0x3f53_e640, &[sem, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x58b1_f937, &[sem, 1]), 0);
    m.write_u32(OUT, 0x1234_5678).unwrap();
    k.clock_us = 1000;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(m.read_u32(OUT).unwrap(), 0x1234_5678);
    assert_eq!(call(&mut k, &mut c, &mut m, TERM_DELETE, &[id]), 0);
    assert_eq!(
        library(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        before
    );
}

#[test]
fn terminating_a_message_pipe_sender_removes_its_live_rendezvous() {
    let (mut k, mut c, mut m) = setup();
    let pipe = call(&mut k, &mut c, &mut m, 0x7c0d_c2a0, &[NAME, 2, 0, 0, 0]);
    let target = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[target, 0, 0]);
    m.write_u8(OUT, 0x73).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        0x876d_bfad,
        &[pipe, OUT, 1, 0, 0, 0],
    );
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, TERM_DELETE, &[target]);
    m.write_u8(OUT + 4, 0xa5).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0xdf52_098f,
            &[pipe, OUT + 4, 1, 0, 0]
        ),
        0x8002_01b4
    );
    assert_eq!(m.read_u8(OUT + 4).unwrap(), 0xa5);
}

#[test]
fn thread_end_releases_normal_mutexes_but_preserves_lightweight_dead_owner_workarea() {
    let (mut k, mut c, mut m) = setup();
    let normal = call(&mut k, &mut c, &mut m, 0xb7d0_98c6, &[NAME, 0, 0, 0]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x19cf_f145, &[OUT, NAME, 0, 0, 0]),
        0
    );
    let target = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[target, 0, 0]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0xb011_b11f, &[normal, 1, 0]),
        0
    );
    assert_eq!(
        library(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0xbea4_6419,
            &[OUT, 1, 0]
        ),
        0
    );
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, TERMINATE, &[target]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x0ddc_d2c9, &[normal, 1]), 0);
    assert_eq!(m.read_u32(OUT).unwrap(), 1);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), target);
    assert_eq!(
        library(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0xdc69_2ee3,
            &[OUT, 1]
        ),
        0x8002_01cb
    );
}

#[test]
fn dispatch_suspension_defers_ready_thread_and_resume_zero_preserves_pending_work() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND, &[]), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND, &[]), 0);
    c.r[16] = 0x1234_5678;
    c.jump(ENTRY + 0x500);
    assert_eq!(call(&mut k, &mut c, &mut m, 0xd59e_ad2f, &[id]), 0);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[16], 0x1234_5678);
    assert_eq!(call(&mut k, &mut c, &mut m, RESUME, &[0]), 0);
    assert!(!k.dispatch_enabled());
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, RESUME, &[1]), 0);
    assert_eq!(k.current_thread(), id);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(c.pc, ENTRY + 0x500);
    assert_eq!(c.r[16], 0x1234_5678);
}

#[test]
fn disabled_dispatch_rejects_even_immediate_waits_without_consuming_resources() {
    let (mut k, mut c, mut m) = setup();
    let sem = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 1, 1, 0]);
    let mutex = call(&mut k, &mut c, &mut m, 0xb7d0_98c6, &[NAME, 0, 0, 0]);
    call(&mut k, &mut c, &mut m, SUSPEND, &[]);
    for (nid, args) in [
        (0x4e3a_1105, vec![sem, 1, 0]),
        (0x6d21_2bac, vec![sem, 1, 0]),
        (0xb011_b11f, vec![mutex, 0, 0]),
        (0x5bf4_dd27, vec![mutex, 1, 0]),
        (SLEEP, vec![]),
        (0xcead_eb47, vec![1]),
    ] {
        assert_eq!(call(&mut k, &mut c, &mut m, nid, &args), 0x8002_01a7);
        assert_eq!(
            k.threads().find(|t| t.id == 1).unwrap().state,
            ThreadState::Running
        );
    }
    assert_eq!(call(&mut k, &mut c, &mut m, 0x58b1_f937, &[sem, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x0ddc_d2c9, &[mutex, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, WAIT_END, &[0, 0]), 0x8002_0197);
}

#[test]
fn create_thread_resumes_dispatch_but_starting_a_precreated_better_thread_defers_it() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, SUSPEND, &[]);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    assert_eq!(k.current_thread(), 1);
    assert!(!k.dispatch_enabled());
    create(&mut k, &mut c, &mut m, 0x40, 0);
    assert!(k.dispatch_enabled());
    assert_eq!(k.current_thread(), id);
}

#[test]
fn irq_and_deadline_run_during_dispatch_suspension_without_thread_preemption() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    call(&mut k, &mut c, &mut m, 0xcead_eb47, &[1000]);
    let handler = ENTRY + 0x700;
    library(
        &mut k,
        &mut c,
        &mut m,
        "InterruptManager",
        0xca04_a2b9,
        &[30, 0, handler, 0],
    );
    library(
        &mut k,
        &mut c,
        &mut m,
        "InterruptManager",
        0xfb8e_22ec,
        &[30, 0],
    );
    call(&mut k, &mut c, &mut m, SUSPEND, &[]);
    c.jump(ENTRY + 0x600);
    c.r[16] = 0xfeed_beef;
    let deadline = psp::devices::Devices::next_vblank(k.clock_us);
    k.advance_cycles(((deadline - k.clock_us) * 222) as u32);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, handler);
    assert_eq!(call(&mut k, &mut c, &mut m, RESUME, &[1]), 0x8002_0064);
    library(
        &mut k,
        &mut c,
        &mut m,
        "InterruptManager",
        0x8a38_9411,
        &[30, 0],
    );
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, ENTRY + 0x600);
    assert_eq!(c.r[16], 0xfeed_beef);
    assert!(!k.dispatch_enabled());
    assert_eq!(
        k.threads().find(|t| t.id == id).unwrap().state,
        ThreadState::Ready
    );
    call(&mut k, &mut c, &mut m, RESUME, &[1]);
    assert_eq!(k.current_thread(), id);
}

#[test]
fn modern_termination_guards_and_interrupt_masked_dispatch_preserve_state() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x30, 0);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    k.compiled_sdk = 0x0308_0000;
    call(&mut k, &mut c, &mut m, SUSPEND, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, TERMINATE, &[0]), 0x8002_01a7);
    assert_eq!(call(&mut k, &mut c, &mut m, TERM_DELETE, &[0]), 0x8002_0197);
    assert_eq!(
        call(&mut k, &mut c, &mut m, TERM_DELETE, &[id]),
        0x8002_01a7
    );
    assert_eq!(call(&mut k, &mut c, &mut m, 0xaa73_c935, &[0]), 0x8002_01a7);
    library(&mut k, &mut c, &mut m, "Kernel_Library", 0x0929_68f4, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND, &[]), 0x8002_0066);
    assert_eq!(call(&mut k, &mut c, &mut m, RESUME, &[1]), 0x8002_0066);
    assert!(!k.dispatch_enabled());
    assert_eq!(
        k.threads().find(|t| t.id == id).unwrap().state,
        ThreadState::Ready
    );
}

#[test]
fn stack_free_size_scans_real_ff_prefix_and_no_fillstack_is_not_fabricated() {
    let (mut k, mut c, mut m) = setup();
    for attr in [0, 0x0010_0000] {
        let id = create(&mut k, &mut c, &mut m, 0x30, attr);
        let stack = k.threads().find(|t| t.id == id).unwrap().stack;
        let initial = call(&mut k, &mut c, &mut m, FREE_STACK, &[id]);
        if attr == 0 {
            assert!(initial > 0xe00);
        } else {
            assert_eq!(initial, 0);
        }
        m.fill(stack.address + 16, 64, 0xff).unwrap();
        m.write_u8(stack.address + 16 + 37, 0).unwrap();
        assert_eq!(call(&mut k, &mut c, &mut m, FREE_STACK, &[id]), 36);
        m.write_u8(stack.address + 16 + 37, 0xff).unwrap();
        assert!(call(&mut k, &mut c, &mut m, FREE_STACK, &[id]) >= 64);
    }
    assert!(call(&mut k, &mut c, &mut m, FREE_STACK, &[0]) > 0x200);
    assert_eq!(
        call(&mut k, &mut c, &mut m, FREE_STACK, &[u32::MAX]),
        0x8002_0198
    );
}

#[test]
fn natural_return_with_dispatch_suspended_is_an_atomic_explicit_boundary() {
    let (mut k, mut c, mut m) = setup();
    call(&mut k, &mut c, &mut m, SUSPEND, &[]);
    c.r[2] = 7;
    assert!(matches!(
        k.handle_return(&mut c, &mut m),
        Err(KernelError::State(
            "thread return/legacy exit with dispatch suspended is unmeasured"
        ))
    ));
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(call(&mut k, &mut c, &mut m, EXIT_STATUS, &[1]), 0x8002_01a4);
    assert!(!k.dispatch_enabled());
}

#[test]
fn release_wait_ends_another_threads_wait_with_release_wait_and_leaves_the_object_queue() {
    const RELEASE: u32 = 0x2c34_e053;
    let (mut k, mut c, mut m) = setup();
    let sem = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 0, 1, 0]);
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    assert_eq!(k.current_thread(), id);
    call(&mut k, &mut c, &mut m, 0x4e3a_1105, &[sem, 1, 0]);
    assert_eq!(k.current_thread(), 1, "the worker waits on the semaphore");
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[0]), 0x8002_0197, "not the caller");
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[1]), 0x8002_0197);
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[0x7777]), 0x8002_0198);
    call(&mut k, &mut c, &mut m, RELEASE, &[id]);
    assert_eq!(k.current_thread(), id, "released, and of a higher priority");
    assert_eq!(c.r[2], 0x8002_01aa, "its WaitSema returns RELEASE_WAIT");
    m.write_u32(OUT, 56).unwrap();
    call(&mut k, &mut c, &mut m, 0xbc6f_ebc5, &[sem, OUT]);
    assert_eq!(m.read_u32(OUT + 52).unwrap(), 0, "no longer queued");
    // A thread that is not waiting cannot be released; a sleeping one can.
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[1]), 0x8002_01a6);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(k.current_thread(), 1);
    assert!(matches!(k.threads().find(|t| t.id == id).unwrap().state, ThreadState::Sleeping));
    call(&mut k, &mut c, &mut m, RELEASE, &[id]);
    assert_eq!((k.current_thread(), c.r[2]), (id, 0x8002_01aa));
}

#[test]
fn a_suspended_thread_keeps_its_wait_but_runs_only_once_resumed() {
    const SUSPEND_THREAD: u32 = 0x9944_f31f;
    const RESUME_THREAD: u32 = 0x7515_6e8f;
    let (mut k, mut c, mut m) = setup();
    let sem = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 0, 1, 0]);
    let id = create(&mut k, &mut c, &mut m, 0x10, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND_THREAD, &[id]), 0x8002_01a2, "dormant");
    call(&mut k, &mut c, &mut m, START, &[id, 0, 0]);
    call(&mut k, &mut c, &mut m, 0x4e3a_1105, &[sem, 1, 0]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND_THREAD, &[1]), 0x8002_0197, "not the caller");
    assert_eq!(call(&mut k, &mut c, &mut m, RESUME_THREAD, &[id]), 0x8002_01a5, "not suspended");
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND_THREAD, &[id]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, SUSPEND_THREAD, &[id]), 0x8002_01a3, "already");
    m.write_u32(OUT, 108).unwrap();
    call(&mut k, &mut c, &mut m, 0x17c1_684e, &[id, OUT]);
    assert_eq!(m.read_u32(OUT + 0x28).unwrap(), 12, "WAIT | SUSPEND");
    // The semaphore ends its wait, but the suspended thread does not run.
    call(&mut k, &mut c, &mut m, 0x3f53_e640, &[sem, 1]);
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, 0x17c1_684e, &[id, OUT]);
    assert_eq!(m.read_u32(OUT + 0x28).unwrap(), 8, "SUSPEND, not READY");
    call(&mut k, &mut c, &mut m, RESUME_THREAD, &[id]);
    assert_eq!((k.current_thread(), c.r[2]), (id, 0), "resumed: it runs with its wait's result");
}
