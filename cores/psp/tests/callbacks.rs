use psp::kernel::{CALLBACK_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const CALLBACK: u32 = ENTRY + 0x100;
const NAME: u32 = ENTRY + 0x1000;
const OUT: u32 = ENTRY + 0x1100;
const TIMER: u32 = ENTRY + 0x1200;
const CREATE: u32 = 0xe81c_af8f;
const NOTIFY: u32 = 0xc11b_a8c4;
const CHECK: u32 = 0x349d_6d6c;
const SLEEP: u32 = 0x9ace_131e;
const SLEEP_CB: u32 = 0x8282_6f70;
const WAKE: u32 = 0xd59e_ad2f;
const WAIT_EVENT_CB: u32 = 0x328c_546a;
const LOCK_MUTEX_CB: u32 = 0x5bf4_dd27;
const CREATE_MUTEX: u32 = 0xb7d0_98c6;
const TRY_MUTEX: u32 = 0x0ddc_d2c9;
const UNLOCK_MUTEX: u32 = 0x6b30_100f;
const REFER_MUTEX: u32 = 0xa9c2_cb9a;

fn mutex_info(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> [u32; 3] {
    m.write_u32(OUT, 56).unwrap();
    assert_eq!(call(k, c, m, REFER_MUTEX, &[id, OUT]), 0);
    std::array::from_fn(|index| m.read_u32(OUT + 44 + index as u32 * 4).unwrap())
}

#[test]
fn mutex_cb_runs_a_pending_callback_before_acquiring_a_free_mutex() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
    let cb = callback(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 456]);
    c.jump(ENTRY + 0x330);
    c.r[16] = 0xfeed_beef;
    call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, 0]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(&c.r[4..7], &[1, 456, 123]);
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [0, u32::MAX, 1]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, 0]),
        0x8002_0064
    );
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x330);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.r[16], 0xfeed_beef);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [1, 1, 0]);
    assert_eq!(k.threads().find(|t| t.id == 1).unwrap().release_count, 1);
}

#[test]
fn recursive_lock_cb_rechecks_ownership_and_overflow_after_its_callback() {
    for overflow in [false, true] {
        let (mut k, mut c, mut m) = setup();
        let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0x200, 1, 0]);
        let cb = callback(&mut k, &mut c, &mut m);
        call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
        c.jump(ENTRY + 0x344);
        call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 2, 0]);
        assert_eq!(c.pc, CALLBACK);
        assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [1, 1, 1]);
        if overflow {
            assert_eq!(
                call(
                    &mut k,
                    &mut c,
                    &mut m,
                    TRY_MUTEX,
                    &[id, i32::MAX as u32 - 2]
                ),
                0
            );
        }
        returned(&mut k, &mut c, &mut m, 0);
        assert_eq!(c.pc, ENTRY + 0x344);
        assert_eq!(c.r[2], if overflow { 0x8002_01c6 } else { 0 });
        assert_eq!(
            mutex_info(&mut k, &mut c, &mut m, id),
            [if overflow { i32::MAX as u32 - 1 } else { 3 }, 1, 0]
        );
        assert_eq!(
            k.threads().find(|t| t.id == 1).unwrap().state,
            ThreadState::Running
        );
    }
}

#[test]
fn deleting_the_pending_callback_in_an_irq_does_not_park_a_free_mutex_wait() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
    let cb = callback(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    let handler = ENTRY + 0x500;
    assert_eq!(
        library_call(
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
        library_call(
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
    c.jump(ENTRY + 0x348);
    c.r[16] = 0xfeed_1234;
    call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, 0]);
    assert_eq!(c.pc, handler); // IRQ runs before the pending user callback.
    assert_eq!(call(&mut k, &mut c, &mut m, 0xedba_5844, &[cb]), 0);
    assert_eq!(
        library_call(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0x8a38_9411,
            &[30, 0]
        ),
        0
    );
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY + 0x348);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.r[16], 0xfeed_1234);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [1, 1, 0]);
}

#[test]
fn another_thread_can_acquire_the_free_mutex_while_lock_cb_is_in_its_callback() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
    let cb = callback(&mut k, &mut c, &mut m);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    c.jump(ENTRY + 0x334);
    call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, 0]);
    c.r[16] = 0xfeed_babe;
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[other, 0x10]);
    assert_eq!(k.current_thread(), other);
    assert_eq!(call(&mut k, &mut c, &mut m, TRY_MUTEX, &[id, 1]), 0);
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[other, 0x30]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[16], 0xfeed_babe);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(k.current_thread(), other);
    assert_eq!(
        *k.threads()
            .find(|t| t.id == 1)
            .unwrap()
            .effective_wait_state(),
        ThreadState::WaitingMutex { id, count: 1 }
    );
    call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 1]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, ENTRY + 0x334);
    assert_eq!(c.r[2], 0);
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [1, 1, 0]);
}

#[test]
fn timeout_or_deletion_during_lock_cb_does_not_acquire_after_callback_return() {
    for delete in [false, true] {
        let (mut k, mut c, mut m) = setup();
        let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
        let cb = callback(&mut k, &mut c, &mut m);
        m.write_u32(TIMER, 50).unwrap();
        call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
        c.jump(ENTRY + 0x338);
        call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, TIMER]);
        assert_eq!(c.pc, CALLBACK);
        if delete {
            assert_eq!(call(&mut k, &mut c, &mut m, 0xf817_0fbe, &[id]), 0);
        } else {
            k.clock_us = 50;
        }
        c.r[2] = 0x1234_5678;
        k.poll_scheduler(&mut c, &mut m).unwrap();
        assert_eq!(c.r[2], 0x1234_5678);
        returned(&mut k, &mut c, &mut m, 0);
        assert_eq!(c.pc, ENTRY + 0x338);
        assert_eq!(c.r[2], if delete { 0x8002_01b5 } else { 0x8002_01a8 });
        assert_eq!(
            k.threads().find(|t| t.id == 1).unwrap().state,
            ThreadState::Running
        );
        if delete {
            assert_eq!(
                call(&mut k, &mut c, &mut m, REFER_MUTEX, &[id, OUT]),
                0x8002_01c3
            );
        } else {
            assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [0, u32::MAX, 0]);
        }
    }
}

#[test]
fn free_lock_cb_with_zero_timeout_keeps_the_ready_callback_and_delivers_timeout_separately() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
    let cb = callback(&mut k, &mut c, &mut m);
    m.write_u32(TIMER, 0).unwrap();
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    c.jump(ENTRY + 0x33c);
    call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, TIMER]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [0, u32::MAX, 0]);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x33c);
    assert_eq!(c.r[2], 0x8002_01a8);
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [0, u32::MAX, 0]);
}

#[test]
fn lock_cb_without_ready_callbacks_acquires_immediately_and_bad_arguments_never_queue() {
    let (mut k, mut c, mut m) = setup();
    let id = call(&mut k, &mut c, &mut m, CREATE_MUTEX, &[NAME, 0, 0, 0]);
    assert_eq!(call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, 0]), 0);
    assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [1, 1, 0]);
    assert_eq!(
        call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &[id, 1, 0]),
        0x8002_01c8
    );
    call(&mut k, &mut c, &mut m, UNLOCK_MUTEX, &[id, 1]);
    let cb = callback(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    for (arguments, expected) in [
        ([id, 0, 0], 0x8002_01bd),
        ([id, 1, TIMER + 1], 0x8002_00d3),
        ([0xdead, 1, 0], 0x8002_01c3),
    ] {
        c.jump(ENTRY + 0x340);
        assert_eq!(
            call(&mut k, &mut c, &mut m, LOCK_MUTEX_CB, &arguments),
            expected
        );
        assert_eq!(c.pc, ENTRY + 0x340);
        assert_eq!(mutex_info(&mut k, &mut c, &mut m, id), [0, u32::MAX, 0]);
    }
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"callback-test\0").unwrap();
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

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    library_call(k, c, m, "ThreadManForUser", nid, args)
}

fn library_call(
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
    assert!(Kernel::supports(&import), "unsupported {nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

fn worker(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = call(
        k,
        c,
        m,
        0x446d_8de6,
        &[NAME, ENTRY + 0x200, priority, 0x1000, 0, 0],
    );
    assert!(id < 0x8000_0000);
    call(k, c, m, 0xf475_845d, &[id, 0, 0]);
    id
}

fn callback(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    call(k, c, m, CREATE, &[NAME, CALLBACK, 123])
}

fn returned(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, value: u32) {
    c.r[2] = value;
    k.handle_callback_return(c, m).unwrap();
}

fn event(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    call(k, c, m, 0x55c2_0a00, &[NAME, 0, 0, 0])
}

#[test]
fn sleep_callback_reparks_then_a_wakeup_during_callback_completes_the_wait() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x300);
    c.r[16] = 0xfeed_beef;
    c.fpu.r[7] = 0x7fc0_0011;
    c.vfpu.registers[19] = 0x1234_5678;
    call(&mut k, &mut c, &mut m, SLEEP_CB, &[]);
    assert_eq!(k.current_thread(), other);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 456]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(&c.r[4..7], &[1, 456, 123]);
    assert_eq!(c.r[31], CALLBACK_RETURN);
    assert_eq!(
        *k.threads()
            .find(|t| t.id == 1)
            .unwrap()
            .effective_wait_state(),
        ThreadState::Sleeping
    );
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(k.current_thread(), other);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Sleeping
    );
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 789]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0x8002_0197);
    // A different thread preempts this live callback and completes its sleep.
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[other, 0x10]);
    assert_eq!(k.current_thread(), other);
    assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0);
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[other, 0x30]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    c.r[16] = 0;
    c.fpu.r[7] = 0;
    c.vfpu.registers[19] = 0;
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x300);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.r[16], 0xfeed_beef);
    assert_eq!(c.fpu.r[7], 0x7fc0_0011);
    assert_eq!(c.vfpu.registers[19], 0x1234_5678);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert!(
        k.threads()
            .find(|t| t.id == 1)
            .unwrap()
            .callback_wait
            .is_none()
    );
}

#[test]
fn normal_sleep_defers_notifications_until_explicit_check() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    assert_eq!(k.current_thread(), other);
    call(&mut k, &mut c, &mut m, WAKE, &[1]);
    assert_eq!(k.current_thread(), 1);
    assert_ne!(c.pc, CALLBACK);
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(c.pc, CALLBACK);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.r[2], 1);
}

#[test]
fn event_signal_inside_callback_preserves_completion_and_output() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let flag = event(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x304);
    call(
        &mut k,
        &mut c,
        &mut m,
        WAIT_EVENT_CB,
        &[flag, 3, 0x20, OUT, 0],
    );
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    assert_eq!(c.pc, CALLBACK);
    call(&mut k, &mut c, &mut m, 0x1fb1_5a32, &[flag, 3]);
    assert_eq!(m.read_u32(OUT).unwrap(), 3);
    assert_eq!(
        *k.threads()
            .find(|t| t.id == 1)
            .unwrap()
            .effective_wait_state(),
        ThreadState::Ready
    );
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x304);
    assert_eq!(c.r[2], 0);
}

#[test]
fn another_thread_signals_a_preempted_callback_without_losing_its_context() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let flag = event(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x310);
    call(&mut k, &mut c, &mut m, WAIT_EVENT_CB, &[flag, 1, 0, OUT, 0]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    c.r[16] = 0xfeed_cafe;
    let other = worker(&mut k, &mut c, &mut m, 0x10);
    assert_eq!(k.current_thread(), other);
    call(&mut k, &mut c, &mut m, 0x1fb1_5a32, &[flag, 1]);
    assert_eq!(k.current_thread(), other);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[16], 0xfeed_cafe);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x310);
    assert_eq!(c.r[2], 0);
}

#[test]
fn timeout_during_callback_never_overwrites_live_cpu_and_resumes_with_timeout() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let flag = event(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(TIMER, 50).unwrap();
    c.jump(ENTRY + 0x308);
    call(
        &mut k,
        &mut c,
        &mut m,
        WAIT_EVENT_CB,
        &[flag, 1, 0, OUT, TIMER],
    );
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    c.r[2] = 0x1234_5678;
    c.r[17] = 0x8765_4321;
    k.advance_cycles(1_000_000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[2], 0x1234_5678);
    assert_eq!(c.r[17], 0x8765_4321);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x308);
    assert_eq!(c.r[2], 0x8002_01a8);
}

#[test]
fn semaphore_signal_during_callback_consumes_count_and_resumes_waiter() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let sema = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 0, 2, 0]);
    worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x30c);
    call(&mut k, &mut c, &mut m, 0x6d21_2bac, &[sema, 2, 0]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 7]);
    assert_eq!(c.pc, CALLBACK);
    call(&mut k, &mut c, &mut m, 0x3f53_e640, &[sema, 2]);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x30c);
    assert_eq!(c.r[2], 0);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x58b1_f937, &[sema, 1]),
        0x8002_01ad
    );
}

#[test]
fn semaphore_timeout_during_callback_is_delivered_only_to_the_waiter() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let sema = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[NAME, 0, 0, 1, 0]);
    worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(TIMER, 50).unwrap();
    call(&mut k, &mut c, &mut m, 0x6d21_2bac, &[sema, 1, TIMER]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    c.r[2] = 0x1234;
    k.advance_cycles(1_000_000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.r[2], 0x1234);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.r[2], 0x8002_01a8);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x3f53_e640, &[sema, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x58b1_f937, &[sema, 1]), 0);
}

#[test]
fn delay_deadline_during_callback_keeps_the_callback_running_until_return() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x314);
    call(&mut k, &mut c, &mut m, 0x68da_9e36, &[50]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    assert_eq!(c.pc, CALLBACK);
    c.r[2] = 0x5678;
    k.advance_cycles(1_000_000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[2], 0x5678);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x314);
    assert_eq!(c.r[2], 0);
}

#[test]
fn thread_exit_during_wait_callback_wakes_the_saved_thread_end_wait() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let target = worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(TIMER, 1000).unwrap();
    c.jump(ENTRY + 0x318);
    call(&mut k, &mut c, &mut m, 0x840e_8133, &[target, TIMER]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    assert_eq!(c.pc, CALLBACK);
    c.r[16] = 0xabcdef;
    call(&mut k, &mut c, &mut m, 0x71bc_9871, &[target, 0x10]);
    assert_eq!(k.current_thread(), target);
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[16], 0xabcdef);
    assert_eq!(m.read_u32(TIMER).unwrap(), 1000);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x318);
    assert_eq!(c.r[2], 0);
}

#[test]
fn different_threads_can_have_callback_frames_without_corrupting_each_other() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, SLEEP_CB, &[]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    c.r[16] = 0xaaaa_aaaa;
    let other = worker(&mut k, &mut c, &mut m, 0x10);
    assert_eq!(k.current_thread(), other);
    let second = callback(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, NOTIFY, &[second, 2]);
    c.r[16] = 0xbbbb_bbbb;
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(c.pc, CALLBACK);
    c.r[16] = 0;
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.r[16], 0xbbbb_bbbb);
    // Complete the first owner's sleep from this other callback owner.
    assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0);
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[16], 0xaaaa_aaaa);
    assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0x8002_0197);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
}

#[test]
fn callback_module_gp_and_t9_are_installed_and_original_gp_restored() {
    let (mut k, mut c, mut m) = setup();
    k.modules = Some(psp::modules::ModuleManager::new(psp::elf::Executable {
        entry: ENTRY,
        loaded_segments: 1,
        gp: Some(ENTRY + 0x3000),
        module_name: Some("callback-module".into()),
        exports: vec![],
        imports: vec![],
        image_info: Default::default(),
        segments: vec![LoadedSegment {
            address: ENTRY,
            size: 0x400,
            flags: 7,
        }],
    }));
    c.r[28] = ENTRY + 0x2000;
    let cb = callback(&mut k, &mut c, &mut m);
    c.r[28] = ENTRY + 0x2100;
    c.r[25] = ENTRY + 0x40;
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(c.r[28], ENTRY + 0x3000);
    assert_eq!(c.r[25], CALLBACK);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.r[28], ENTRY + 0x2100);
    assert_eq!(c.r[25], ENTRY + 0x40);
}

#[test]
fn callback_without_module_metadata_uses_registration_gp() {
    let (mut k, mut c, mut m) = setup();
    c.r[28] = ENTRY + 0x2200;
    let cb = callback(&mut k, &mut c, &mut m);
    c.r[28] = ENTRY + 0x2300;
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(c.r[28], ENTRY + 0x2200);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.r[28], ENTRY + 0x2300);
}

#[test]
fn notifications_are_drained_and_nonzero_return_deletes_callback() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 2]);
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(&c.r[4..6], &[2, 2]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 3]);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(&c.r[4..6], &[1, 3]);
    returned(&mut k, &mut c, &mut m, 1);
    assert_eq!(call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 4]), 0x8002_00cb);
}

#[test]
fn nested_check_and_nested_suspended_wait_are_explicit_context_errors() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let flag = event(&mut k, &mut c, &mut m);
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    call(&mut k, &mut c, &mut m, SLEEP_CB, &[]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    assert_eq!(call(&mut k, &mut c, &mut m, CHECK, &[]), 0x8002_0064);
    assert_eq!(call(&mut k, &mut c, &mut m, SLEEP_CB, &[]), 0x8002_0064);
    assert_eq!(
        call(&mut k, &mut c, &mut m, WAIT_EVENT_CB, &[flag, 1, 0, OUT, 0]),
        0x8002_0064
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x402f_cf22, &[flag, 1, 0, OUT, 0]),
        0x8002_01a7
    );
    assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0x8002_0197);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(k.current_thread(), other);
    assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0);
    assert_eq!(c.r[2], 0);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
}

fn owned_lwmutex(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    assert_eq!(call(k, c, m, 0x19cf_f145, &[OUT, NAME, 0, 0, 0]), 0);
    let owner = worker(k, c, m, 0x10);
    assert_eq!(
        library_call(k, c, m, "Kernel_Library", 0xbea4_6419, &[OUT, 1, 0]),
        0
    );
    call(k, c, m, SLEEP, &[]);
    assert_eq!(k.current_thread(), 1);
    owner
}

#[test]
fn lwmutex_callback_wait_hands_ownership_over_while_its_callback_is_preempted() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let owner = owned_lwmutex(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    c.jump(ENTRY + 0x31c);
    library_call(
        &mut k,
        &mut c,
        &mut m,
        "Kernel_Library",
        0x1fc6_4e09,
        &[OUT, 1, 0],
    );
    assert_eq!(m.read_u32(OUT + 12).unwrap(), 1);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 7]);
    assert_eq!(c.pc, CALLBACK);
    c.r[16] = 0xfeed_babe;
    call(&mut k, &mut c, &mut m, WAKE, &[owner]);
    assert_eq!(k.current_thread(), owner);
    assert_eq!(
        library_call(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0x15b6_446b,
            &[OUT, 1]
        ),
        0
    );
    assert_eq!(m.read_u32(OUT).unwrap(), 1);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 1);
    assert_eq!(m.read_u32(OUT + 12).unwrap(), 0);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(c.r[16], 0xfeed_babe);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x31c);
    assert_eq!(c.r[2], 0);
}

#[test]
fn lwmutex_callback_timeout_preserves_owner_and_the_live_callback_result() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let owner = owned_lwmutex(&mut k, &mut c, &mut m);
    worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(TIMER, 50).unwrap();
    c.jump(ENTRY + 0x320);
    library_call(
        &mut k,
        &mut c,
        &mut m,
        "Kernel_Library",
        0x1fc6_4e09,
        &[OUT, 1, TIMER],
    );
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 8]);
    assert_eq!(c.pc, CALLBACK);
    c.r[2] = 0x1234_5678;
    k.advance_cycles(1_000_000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.r[2], 0x1234_5678);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), owner);
    assert_eq!(m.read_u32(OUT + 12).unwrap(), 0);
    assert_eq!(m.read_u32(TIMER).unwrap(), 0);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x320);
    assert_eq!(c.r[2], 0x8002_01a8);
}

#[test]
fn lwmutex_callback_invalid_pointers_timeout_and_context_never_queue_a_waiter() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let owner = owned_lwmutex(&mut k, &mut c, &mut m);
    for (area, timeout) in [(OUT + 1, 0), (OUT, TIMER + 1)] {
        assert_eq!(
            library_call(
                &mut k,
                &mut c,
                &mut m,
                "Kernel_Library",
                0x1fc6_4e09,
                &[area, 1, timeout]
            ),
            0x8002_00d3
        );
    }
    m.write_u32(TIMER, 0).unwrap();
    assert_eq!(
        library_call(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0x1fc6_4e09,
            &[OUT, 1, TIMER]
        ),
        0x8002_01a8
    );
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 9]);
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(
        library_call(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0x1fc6_4e09,
            &[OUT, 1, 0]
        ),
        0x8002_0064
    );
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), owner);
    assert_eq!(m.read_u32(OUT + 12).unwrap(), 0);
}

#[test]
fn freeing_vpl_during_callback_satisfies_the_saved_allocation_wait() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    let pool = call(&mut k, &mut c, &mut m, 0x56c0_39b5, &[NAME, 2, 0, 0x100, 0]);
    assert!(pool < 0x8000_0000);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0xaf36_d708, &[pool, 0xd8, OUT]),
        0
    );
    let block = m.read_u32(OUT).unwrap();
    worker(&mut k, &mut c, &mut m, 0x30);
    m.write_u32(OUT + 4, 0xdead_beef).unwrap();
    c.jump(ENTRY + 0x324);
    c.r[16] = 0xfeed_1234;
    let gp = c.r[28];
    call(&mut k, &mut c, &mut m, 0xec0a_693f, &[pool, 16, OUT + 4, 0]);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 10]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0xdead_beef);
    assert_eq!(call(&mut k, &mut c, &mut m, 0xb736_e9ff, &[pool, block]), 0);
    let allocated = m.read_u32(OUT + 4).unwrap();
    assert!(allocated >= block && allocated + 16 <= block + 0xd8);
    c.r[16] = 0;
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x324);
    assert_eq!(c.r[2], 0);
    assert_eq!(c.r[16], 0xfeed_1234);
    assert_eq!(c.r[28], gp);
}

#[test]
fn callback_return_cannot_restore_the_callers_load_linked_reservation() {
    let (mut k, mut c, mut m) = setup();
    let cb = callback(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, NOTIFY, &[cb, 1]);
    m.write_u32(OUT, 7).unwrap();
    m.write_u32(ENTRY + 0x30, 0xc230_0000).unwrap(); // ll s0, 0(s1)
    m.write_u32(ENTRY + 0x34, 0xe230_0000).unwrap(); // sc s0, 0(s1)
    c.r[17] = OUT;
    c.jump(ENTRY + 0x30);
    c.step(&mut m).unwrap();
    assert_eq!(c.r[16], 7);
    call(&mut k, &mut c, &mut m, CHECK, &[]);
    assert_eq!(c.pc, CALLBACK);
    returned(&mut k, &mut c, &mut m, 0);
    assert_eq!(c.pc, ENTRY + 0x34);
    c.r[16] = 99;
    c.step(&mut m).unwrap();
    assert_eq!(c.r[16], 0);
    assert_eq!(m.read_u32(OUT).unwrap(), 7);
}
