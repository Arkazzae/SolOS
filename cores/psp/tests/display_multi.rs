//! Multi count/error expectations: PSP hardware tests/display/vblankmulti.expected.
//! Counter/IRQ timing is a functional 60000/1001 Hz model, not cycle accuracy.
use psp::{
    Cpu, Import, LoadedSegment, Memory,
    devices::{DeviceResult, Devices},
    kernel::{CALLBACK_RETURN, Kernel, ThreadState},
};
const ENTRY: u32 = 0x08804000;
const NAME: u32 = ENTRY + 0x1000;
const CB: u32 = ENTRY + 0x100;
const HANDLER: u32 = ENTRY + 0x200;
const MULTI: u32 = 0x40f1469c;
const MULTI_CB: u32 = 0x77ed8b3a;
fn direct(
    d: &mut Devices,
    c: &mut Cpu,
    m: &mut Memory,
    nid: u32,
    count: u32,
    now: u64,
    id: u32,
) -> DeviceResult {
    c.r[4] = count;
    d.invoke(
        &Import {
            library: "sceDisplay".into(),
            nid,
            stub: ENTRY,
        },
        c,
        m,
        now,
        id,
    )
    .unwrap()
}
fn setup() -> (Kernel, Cpu, Memory) {
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    m.load(NAME, b"multi-test\0").unwrap();
    let k = Kernel::boot(
        &mut c,
        &mut m,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x4000,
            flags: 7,
        }],
        ENTRY + 0x2000,
    )
    .unwrap();
    (k, c, m)
}
fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, lib: &str, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let i = Import {
        library: lib.into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&i));
    k.invoke(&i, c, m).unwrap();
    c.r[2]
}
fn thread(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    call(k, c, m, "ThreadManForUser", nid, args)
}
fn worker(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = thread(
        k,
        c,
        m,
        0x446d8de6,
        &[NAME, ENTRY + 0x800, priority, 0x1000, 0, 0],
    );
    assert!(id < 0x80000000);
    assert_eq!(thread(k, c, m, 0xf475845d, &[id, 0, 0]), 0);
    id
}
fn notify(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) {
    let id = thread(k, c, m, 0xe81caf8f, &[NAME, CB, 123]);
    assert!(id < 0x80000000);
    assert_eq!(thread(k, c, m, 0xc11ba8c4, &[id, 456]), 0);
}
fn state(k: &Kernel, id: u32) -> ThreadState {
    k.threads()
        .find(|t| t.id == id)
        .unwrap()
        .effective_wait_state()
        .clone()
}
fn advance(k: &mut Kernel, now: u64) {
    assert!(now >= k.clock_us);
    k.advance_cycles(((now - k.clock_us) * 222).try_into().unwrap());
}
#[test]
fn hardware_three_frame_wait_retries_once_and_next_call_starts_a_new_period() {
    for nid in [MULTI, MULTI_CB] {
        let (mut d, mut c, mut m) = (Devices::new(), Cpu::new(ENTRY), Memory::new());
        assert!(Devices::supports(&Import {
            library: "sceDisplay".into(),
            nid,
            stub: ENTRY
        }));
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 1000, 1),
            DeviceResult::WaitUntil(50050)
        );
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 33367, 1),
            DeviceResult::WaitUntil(50050)
        );
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 50049, 1),
            DeviceResult::WaitUntil(50050)
        );
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 50050, 1),
            DeviceResult::Return(0)
        );
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 50050, 1),
            DeviceResult::WaitUntil(100100)
        );
    }
}
#[test]
fn signed_invalid_counts_do_not_create_consume_or_restart_a_wait_token() {
    for nid in [MULTI, MULTI_CB] {
        let (mut d, mut c, mut m) = (Devices::new(), Cpu::new(ENTRY), Memory::new());
        for count in [0, u32::MAX, 0x80000000] {
            assert_eq!(
                direct(&mut d, &mut c, &mut m, nid, count, 1000, 1),
                DeviceResult::Return(0x800001fe)
            );
        }
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 1000, 1),
            DeviceResult::WaitUntil(50050)
        );
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 0, 2000, 1),
            DeviceResult::Return(0x800001fe)
        );
        assert_eq!(
            direct(&mut d, &mut c, &mut m, nid, 3, 50050, 1),
            DeviceResult::Return(0)
        );
    }
}
#[test]
fn vblank_phase_and_different_threads_have_independent_future_targets() {
    let (mut d, mut c, mut m) = (Devices::new(), Cpu::new(ENTRY), Memory::new());
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 0, 1),
        DeviceResult::WaitUntil(50050)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 1, 0, 2),
        DeviceResult::WaitUntil(16684)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 1, 16684, 2),
        DeviceResult::Return(0)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 16684, 1),
        DeviceResult::WaitUntil(50050)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI, 2, 16684, 3),
        DeviceResult::WaitUntil(50050)
    );
    assert!(
        matches!(direct(&mut d,&mut c,&mut m,MULTI,i32::MAX as u32,50050,4),DeviceResult::WaitUntil(t) if t>50050)
    );
}
#[test]
fn forbidden_wait_does_not_leave_a_token_and_existing_token_survives_a_forbidden_retry() {
    let (mut d, mut c, mut m) = (Devices::new(), Cpu::new(ENTRY), Memory::new());
    let import = Import {
        library: "sceDisplay".into(),
        nid: MULTI_CB,
        stub: ENTRY,
    };
    c.r[4] = 3;
    assert_eq!(
        d.invoke_with_wait_allowed(&import, &mut c, &mut m, 1000, 1, false)
            .unwrap(),
        DeviceResult::Return(0x800201a7)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 60000, 1),
        DeviceResult::WaitUntil(100100)
    );
    c.r[4] = 3;
    assert_eq!(
        d.invoke_with_wait_allowed(&import, &mut c, &mut m, 70000, 1, false)
            .unwrap(),
        DeviceResult::Return(0x800201a7)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 100100, 1),
        DeviceResult::Return(0)
    );
}
#[test]
fn cancelling_thread_tokens_preserves_other_waiters_and_registered_device_callback() {
    let (mut d, mut c, mut m) = (Devices::new(), Cpu::new(ENTRY), Memory::new());
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 1000, 1),
        DeviceResult::WaitUntil(50050)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 1000, 2),
        DeviceResult::WaitUntil(50050)
    );
    let umd = |nid| Import {
        library: "sceUmdUser".into(),
        nid,
        stub: ENTRY,
    };
    c.r[4] = 42;
    assert_eq!(
        d.invoke(&umd(0xaee7404d), &mut c, &mut m, 1000, 1).unwrap(),
        DeviceResult::Return(0)
    );
    c.r[4] = 0x20;
    c.r[5] = 100;
    assert_eq!(
        d.invoke(&umd(0x56202973), &mut c, &mut m, 1000, 1).unwrap(),
        DeviceResult::WaitUntil(1100)
    );
    d.cancel_thread_waits(1);
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 1, 2000, 1),
        DeviceResult::WaitUntil(16684)
    );
    assert_eq!(
        direct(&mut d, &mut c, &mut m, MULTI_CB, 3, 2000, 2),
        DeviceResult::WaitUntil(50050)
    );
    c.r[4] = 0x20;
    c.r[5] = 10000;
    assert_eq!(
        d.invoke(&umd(0x56202973), &mut c, &mut m, 2000, 1).unwrap(),
        DeviceResult::WaitUntil(3000)
    );
    d.take_callback_notifications();
    d.set_disc_present(true);
    assert_eq!(d.take_callback_notifications(), [(42, 0x12)]);
}
#[test]
fn callback_returns_to_original_absolute_deadline_and_preserves_caller_context() {
    let (mut k, mut c, mut m) = setup();
    let other = worker(&mut k, &mut c, &mut m, 0x30);
    notify(&mut k, &mut c, &mut m);
    c.r[16] = 0xfeedbeef;
    c.r[28] = 0x08809000;
    c.fpu.r[7] = 0x7fc00011;
    call(&mut k, &mut c, &mut m, "sceDisplay", MULTI_CB, &[3]);
    assert_eq!(c.pc, CB);
    assert_eq!(c.r[31], CALLBACK_RETURN);
    assert_eq!(&c.r[4..7], &[1, 456, 123]);
    assert_eq!(state(&k, 1), ThreadState::Delayed(50050));
    advance(&mut k, 20000);
    c.r[16] = 0;
    c.r[28] = 0;
    c.fpu.r[7] = 0;
    c.r[2] = 99;
    k.handle_callback_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), other);
    assert_eq!(state(&k, 1), ThreadState::Delayed(50050));
    thread(&mut k, &mut c, &mut m, 0xceadeb47, &[100000]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(k.clock_us, 50050);
    assert_eq!(c.pc, ENTRY);
    assert_eq!(c.r[16], 0xfeedbeef);
    assert_eq!(c.r[28], 0x08809000);
    assert_eq!(c.fpu.r[7], 0x7fc00011);
    assert_eq!(
        call(&mut k, &mut c, &mut m, "sceDisplay", MULTI_CB, &[3]),
        0
    );
    assert_eq!(k.clock_us, 50050);
    assert_eq!(state(&k, 1), ThreadState::Running);
}
#[test]
fn deadline_during_callback_completes_wait_without_overwriting_live_callback_cpu() {
    let (mut k, mut c, mut m) = setup();
    worker(&mut k, &mut c, &mut m, 0x30);
    notify(&mut k, &mut c, &mut m);
    c.r[16] = 0x12345678;
    call(&mut k, &mut c, &mut m, "sceDisplay", MULTI_CB, &[3]);
    assert_eq!(c.pc, CB);
    c.r[16] = 0x76543210;
    c.r[2] = 0x55;
    advance(&mut k, 60000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, CB);
    assert_eq!(c.r[16], 0x76543210);
    assert_eq!(c.r[2], 0x55);
    k.handle_callback_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, ENTRY);
    assert_eq!(c.r[16], 0x12345678);
    assert_eq!(
        call(&mut k, &mut c, &mut m, "sceDisplay", MULTI_CB, &[3]),
        0
    );
    assert_eq!(k.clock_us, 60000);
}
#[test]
fn noncallback_multi_defers_notifications_until_explicit_callback_check() {
    let (mut k, mut c, mut m) = setup();
    notify(&mut k, &mut c, &mut m);
    call(&mut k, &mut c, &mut m, "sceDisplay", MULTI, &[3]);
    assert_eq!(c.pc, ENTRY);
    assert_eq!(k.clock_us, 50050);
    assert_eq!(call(&mut k, &mut c, &mut m, "sceDisplay", MULTI, &[3]), 0);
    assert_ne!(c.pc, CB);
    thread(&mut k, &mut c, &mut m, 0x349d6d6c, &[]);
    assert_eq!(c.pc, CB);
}
#[test]
fn invalid_count_precedes_dispatch_and_irq_guards_and_positive_counts_never_block_in_them() {
    for disabled in [false, true] {
        let (mut k, mut c, mut m) = setup();
        call(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xca04a2b9,
            &[30, 0, HANDLER, 0],
        );
        call(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xfb8e22ec,
            &[30, 0],
        );
        if disabled {
            assert_eq!(thread(&mut k, &mut c, &mut m, 0x3ad58b8c, &[]), 1);
            for nid in [MULTI, MULTI_CB] {
                assert_eq!(
                    call(&mut k, &mut c, &mut m, "sceDisplay", nid, &[0]),
                    0x800001fe
                );
                assert_eq!(
                    call(&mut k, &mut c, &mut m, "sceDisplay", nid, &[1]),
                    0x800201a7
                );
            }
        }
        advance(&mut k, Devices::next_vblank(0));
        k.poll_scheduler(&mut c, &mut m).unwrap();
        assert_eq!(c.pc, HANDLER);
        for nid in [MULTI, MULTI_CB] {
            assert_eq!(
                call(&mut k, &mut c, &mut m, "sceDisplay", nid, &[u32::MAX]),
                0x800001fe
            );
            assert_eq!(
                call(&mut k, &mut c, &mut m, "sceDisplay", nid, &[1]),
                if disabled { 0x800201a7 } else { 0x80020064 }
            );
            assert_eq!(c.pc, HANDLER);
        }
    }
}
#[test]
fn terminated_and_restarted_uid_cannot_inherit_the_old_display_deadline() {
    let (mut k, mut c, mut m) = setup();
    let id = worker(&mut k, &mut c, &mut m, 0x10);
    assert_eq!(k.current_thread(), id);
    call(&mut k, &mut c, &mut m, "sceDisplay", MULTI, &[3]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(state(&k, id), ThreadState::Delayed(50050));
    assert_eq!(thread(&mut k, &mut c, &mut m, 0x616403ba, &[id]), 0);
    assert_eq!(thread(&mut k, &mut c, &mut m, 0xf475845d, &[id, 0, 0]), 0);
    assert_eq!(k.current_thread(), id);
    call(&mut k, &mut c, &mut m, "sceDisplay", MULTI, &[1]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(state(&k, id), ThreadState::Delayed(16684));
}

#[test]
fn masked_interrupts_reject_positive_multi_but_invalid_count_keeps_its_parameter_error() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(
        call(&mut k, &mut c, &mut m, "Kernel_Library", 0x092968f4, &[]),
        1
    );
    for nid in [MULTI, MULTI_CB] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, "sceDisplay", nid, &[0]),
            0x800001fe
        );
        assert_eq!(
            call(&mut k, &mut c, &mut m, "sceDisplay", nid, &[1]),
            0x800201a7
        );
        assert_eq!(state(&k, 1), ThreadState::Running);
    }
}
