use ps2::{
    iop_kernel::{self as k, CallOutcome, Kernel, ThreadConfig, ThreadId, ThreadState},
    iop_vblank::{Action, Edge, Error, GUEST_SLOTS, Guest, Vblank, WaitKind},
};
fn setup() -> (Kernel, Vblank) {
    let mut k = Kernel::new();
    let v = Vblank::new(&mut k).unwrap();
    (k, v)
}
fn guest(pc: u32) -> Guest {
    Guest {
        pc,
        gp: 0xa000_4000 | pc,
    }
}
fn thread(k: &mut Kernel) -> ThreadId {
    let id = k
        .create_thread(ThreadConfig {
            entry: 0x1000,
            gp: 0x9000,
            stack_base: 0x20000,
            stack_size: 0x400,
            priority: 32,
            attr: k::TH_C,
            option: 0,
        })
        .unwrap();
    k.start_thread(id, 0, 0x8000).unwrap();
    id
}
fn wait(k: &mut Kernel, v: &Vblank, kind: WaitKind) -> ThreadId {
    let id = thread(k);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, id);
    assert_eq!(v.wait(kind, k), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    id
}
fn event(k: &Kernel, v: &Vblank) -> u32 {
    k.event_status(v.event_id()).unwrap().current
}
fn invocation(a: Action) -> (u64, u32) {
    match a {
        Action::Invoke { token, pc, .. } => (token, pc),
        _ => panic!("not guest action: {a:?}"),
    }
}

#[test]
fn private_multi_event_starts_empty_and_waiting_cannot_synthesize_a_blank_edge() {
    let (mut k, v) = setup();
    let status = k.event_status(v.event_id()).unwrap();
    assert_eq!(
        (status.attr, status.initial, status.current),
        (k::EA_MULTI, 0, 0)
    );
    let _a = wait(&mut k, &v, WaitKind::StartPulse);
    let _b = wait(&mut k, &v, WaitKind::EndPulse);
    let _c = wait(&mut k, &v, WaitKind::BlankLevel);
    let _d = wait(&mut k, &v, WaitKind::NonblankLevel);
    assert_eq!(k.event_status(v.event_id()).unwrap().waiters, 4);
    assert_eq!(v.snapshot().serviced_starts, 0);
    assert_eq!(v.snapshot().free_guest_slots, GUEST_SLOTS);
}

#[test]
fn start_pulse_and_phase_grant_in_sdk_order_and_pulse_clears_in_same_irq() {
    let (mut k, mut v) = setup();
    let level = wait(&mut k, &v, WaitKind::BlankLevel);
    let pulse = wait(&mut k, &v, WaitKind::StartPulse);
    let end = wait(&mut k, &v, WaitKind::EndPulse);
    assert_eq!(v.begin_irq(Edge::Start, &mut k).unwrap(), Action::Complete);
    assert_eq!(event(&k, &v), 2);
    assert_eq!(k.thread_status(level).unwrap().state, ThreadState::Ready);
    assert!(matches!(
        k.thread_status(end).unwrap().state,
        ThreadState::Waiting(_)
    ));
    // Pulse is set first even though the level waiter entered earlier.
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, pulse);
    assert_eq!(d.completion.unwrap().event_bits, Some(1));
    assert_eq!(v.wait(WaitKind::StartPulse, &mut k), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, level);
    assert_eq!(d.completion.unwrap().event_bits, Some(3));
    assert_eq!(
        v.wait(WaitKind::BlankLevel, &mut k),
        CallOutcome::Completed(0)
    );
    k.exit_thread(false).unwrap();
    k.return_context(d).unwrap();
    assert_eq!(v.begin_irq(Edge::End, &mut k).unwrap(), Action::Complete);
    assert_eq!(event(&k, &v), 8);
    assert_eq!(k.thread_status(end).unwrap().state, ThreadState::Ready);
    assert!(matches!(
        k.thread_status(pulse).unwrap().state,
        ThreadState::Waiting(_)
    ));
}

#[test]
fn wait_end_already_outside_blank_still_waits_but_nonblank_level_returns_immediately() {
    let (mut k, mut v) = setup();
    assert_eq!(v.begin_irq(Edge::End, &mut k).unwrap(), Action::Complete);
    assert_eq!(event(&k, &v), 8);
    let end = wait(&mut k, &v, WaitKind::EndPulse);
    let level = thread(&mut k);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, level);
    assert_eq!(
        v.wait(WaitKind::NonblankLevel, &mut k),
        CallOutcome::Completed(0)
    );
    k.exit_thread(false).unwrap();
    k.return_context(d).unwrap();
    assert!(matches!(
        k.thread_status(end).unwrap().state,
        ThreadState::Waiting(_)
    ));
    v.begin_irq(Edge::Start, &mut k).unwrap();
    assert!(matches!(
        k.thread_status(end).unwrap().state,
        ThreadState::Waiting(_)
    ));
    v.begin_irq(Edge::End, &mut k).unwrap();
    assert_eq!(k.thread_status(end).unwrap().state, ThreadState::Ready);
}

#[test]
fn signed_priority_stable_ties_and_builtin_priority128_define_observable_order() {
    let (mut k, mut v) = setup();
    for (pc, priority) in [
        (0x1000, 200),
        (0x1100, 128),
        (0x1200, -20),
        (0x1300, 128),
        (0x1400, 16),
    ] {
        v.register(0, priority, guest(pc), pc + 3, false).unwrap();
    }
    let mut action = v.begin_irq(Edge::Start, &mut k).unwrap();
    let mut pcs = Vec::new();
    while let Action::Invoke { token, pc, gp, a0 } = action {
        assert_eq!(gp, guest(pc).gp);
        assert_eq!(a0, pc + 3);
        assert_eq!(
            event(&k, &v),
            if pc == 0x1200 || pc == 0x1400 { 0 } else { 2 }
        );
        pcs.push(pc);
        action = v.returned(token, 1, &mut k).unwrap();
    }
    assert_eq!(pcs, [0x1200, 0x1400, 0x1100, 0x1300, 0x1000]);
    assert_eq!(action, Action::Complete);
    v.release(0, 0x1100, false).unwrap();
    v.register(0, 128, guest(0x1500), 0, false).unwrap();
    let mut a = v.begin_irq(Edge::Start, &mut k).unwrap();
    let mut pcs = Vec::new();
    while let Action::Invoke { token, pc, .. } = a {
        pcs.push(pc);
        a = v.returned(token, 1, &mut k).unwrap();
    }
    assert_eq!(pcs, [0x1200, 0x1400, 0x1300, 0x1500, 0x1000]);
}

#[test]
fn sixteen_total_nodes_include_two_builtins_and_full_precedes_duplicate_error() {
    let (_, mut v) = setup();
    for i in 0..14 {
        v.register((i & 1) as i32, 16, guest(0x1000 + i * 4), i, false)
            .unwrap();
    }
    assert_eq!(v.snapshot().free_guest_slots, 0);
    assert_eq!(
        (v.snapshot().start_handlers, v.snapshot().end_handlers),
        (7, 7)
    );
    assert_eq!(
        v.register(0, 0, guest(0x1000), 99, false),
        Err(Error::NoMemory)
    );
    v.release(1, 0x1004, false).unwrap();
    assert_eq!(
        v.register(0, 0, guest(0x1000), 99, false),
        Err(Error::AlreadyRegistered)
    );
    assert_eq!(v.release(1, 0x1000, false), Err(Error::NotRegistered));
    assert_eq!(v.register(1, 0, guest(0x1000), 99, false), Ok(()));
    assert_eq!(Error::NoMemory.code(), -400);
    assert_eq!(Error::AlreadyRegistered.code(), -104);
    assert_eq!(Error::NotRegistered.code(), -105);
}

#[test]
fn every_nonzero_startend_selects_end_and_function_identity_preserves_alias_bits() {
    let (mut k, mut v) = setup();
    v.register(
        -99,
        16,
        Guest {
            pc: 0x8000_1000,
            gp: 0,
        },
        7,
        false,
    )
    .unwrap();
    v.register(
        7,
        16,
        Guest {
            pc: 0xa000_1000,
            gp: 0,
        },
        8,
        false,
    )
    .unwrap();
    assert_eq!(v.release(1, 0x1000, false), Err(Error::NotRegistered));
    assert_eq!(v.begin_irq(Edge::Start, &mut k).unwrap(), Action::Complete);
    let a = v.begin_irq(Edge::End, &mut k).unwrap();
    assert!(matches!(
        a,
        Action::Invoke {
            pc: 0x80001000,
            a0: 7,
            ..
        }
    ));
    let (t, _) = invocation(a);
    let a = v.returned(t, 1, &mut k).unwrap();
    assert!(matches!(
        a,
        Action::Invoke {
            pc: 0xa0001000,
            a0: 8,
            ..
        }
    ));
    let (t, _) = invocation(a);
    assert_eq!(v.returned(t, 1, &mut k).unwrap(), Action::Complete);
}

#[test]
fn zero_return_unlinks_only_that_child_and_all_other_int_values_keep_registration() {
    let (mut k, mut v) = setup();
    v.register(0, 16, guest(0x1000), 0, false).unwrap();
    v.register(0, 16, guest(0x1100), 0, false).unwrap();
    let (old, _) = invocation(v.begin_irq(Edge::Start, &mut k).unwrap());
    let (next, pc) = invocation(v.returned(old, 0, &mut k).unwrap());
    assert_eq!(pc, 0x1100);
    assert_eq!(v.returned(old, 1, &mut k), Err(Error::StaleToken));
    assert_eq!(v.returned(next, -7, &mut k).unwrap(), Action::Complete);
    assert_eq!(v.snapshot().start_handlers, 1);
    assert_eq!(v.snapshot().free_guest_slots, 13);
    let (next, pc) = invocation(v.begin_irq(Edge::Start, &mut k).unwrap());
    assert_eq!(pc, 0x1100);
    assert_eq!(
        v.returned(next, i32::MIN, &mut k).unwrap(),
        Action::Complete
    );
    assert_eq!(v.snapshot().serviced_starts, 2);
}

#[test]
fn irq_context_mutation_and_waiting_are_illegal_and_busy_or_stale_calls_are_atomic() {
    let (mut k, mut v) = setup();
    assert_eq!(
        v.register(0, 16, guest(0x1000), 0, true),
        Err(Error::IllegalContext)
    );
    v.register(0, 16, guest(0x1000), 0, false).unwrap();
    let (t, _) = invocation(v.begin_irq(Edge::Start, &mut k).unwrap());
    let before = v.snapshot();
    assert_eq!(
        v.register(0, 1, guest(0x1100), 0, false),
        Err(Error::IllegalContext)
    );
    assert_eq!(v.release(0, 0x1000, false), Err(Error::IllegalContext));
    assert_eq!(
        v.wait(WaitKind::StartPulse, &mut k),
        CallOutcome::Completed(k::KE_ILLEGAL_CONTEXT)
    );
    assert_eq!(v.begin_irq(Edge::End, &mut k), Err(Error::Busy));
    assert_eq!(
        v.returned(t.wrapping_add(1), 1, &mut k),
        Err(Error::StaleToken)
    );
    assert_eq!(v.snapshot(), before);
    assert_eq!(event(&k, &v), 0);
    v.returned(t, 1, &mut k).unwrap();
    assert_eq!(v.release(0, 0x1000, true), Err(Error::IllegalContext));
    for pc in [0, 1, 0x1002] {
        assert_eq!(
            v.register(1, 16, guest(pc), 0, false),
            Err(Error::InvalidHandler(pc))
        );
    }
}

#[test]
fn registered_callback_references_cover_real_code_gp_and_ram_valued_opaque_userdata() {
    let (_, mut v) = setup();
    v.register(
        0,
        16,
        Guest {
            pc: 0x8020_1000,
            gp: 0xa040_3000,
        },
        0xa060_5000,
        false,
    )
    .unwrap();
    assert!(v.references_range(0x1000, 8));
    assert!(v.references_range(0x3000, 1));
    assert!(v.references_range(0x5000, 1));
    assert!(!v.references_range(0x8000, 4));
    v.release(0, 0x80201000, false).unwrap();
    assert!(!v.references_range(0x1000, 8));
    // Opaque MMIO-shaped userdata is valid but never read/dereferenced by Rust.
    v.register(
        1,
        16,
        Guest {
            pc: 0x1000,
            gp: 0xdead_beef,
        },
        0xbf80_1078,
        false,
    )
    .unwrap();
    assert!(!v.references_range(0x1078, 1));
}

#[test]
fn real_kernel_release_terminate_and_suspend_wait_transitions_need_no_synthetic_wakeup_counts() {
    let (mut k, mut v) = setup();
    let released = wait(&mut k, &v, WaitKind::EndPulse);
    let terminated = wait(&mut k, &v, WaitKind::EndPulse);
    let suspended = wait(&mut k, &v, WaitKind::EndPulse);
    k.release_wait(released).unwrap();
    k.terminate_thread(terminated).unwrap();
    k.delete_thread(terminated).unwrap();
    k.suspend_thread(suspended).unwrap();
    assert_eq!(k.event_status(v.event_id()).unwrap().waiters, 1);
    v.begin_irq(Edge::End, &mut k).unwrap();
    let s = k.thread_status(suspended).unwrap();
    assert_eq!(s.state, ThreadState::Ready);
    assert!(s.suspended);
    assert_eq!(s.wakeup_count, 0);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, released);
    assert_eq!(d.completion.unwrap().result, k::KE_RELEASE_WAIT);
    k.exit_thread(false).unwrap();
    k.return_context(d).unwrap();
    assert!(k.dispatch().is_none());
    k.resume_thread(suspended).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, suspended);
    assert_eq!(d.completion.unwrap().event_bits, Some(4));
}

#[test]
fn first_serviced_start_status_is_separate_from_end_and_cannot_be_replayed() {
    let (mut k, mut v) = setup();
    assert_eq!(v.system_status_before(Edge::Start), 0x200);
    assert_eq!(v.system_status_before(Edge::End), 0);
    v.begin_irq(Edge::End, &mut k).unwrap();
    assert_eq!(v.system_status_before(Edge::Start), 0x200);
    v.begin_irq(Edge::Start, &mut k).unwrap();
    assert_eq!(v.system_status_before(Edge::Start), 0);
    v.begin_irq(Edge::Start, &mut k).unwrap();
    assert_eq!(v.snapshot().serviced_starts, 2);
}

#[test]
fn callback_tokens_cannot_complete_a_new_vm_after_reboot_even_with_identical_registrations() {
    let (mut k, mut v) = setup();
    v.register(0, 16, guest(0x1000), 0, false).unwrap();
    let (old, _) = invocation(v.begin_irq(Edge::Start, &mut k).unwrap());
    let (mut fresh_kernel, mut fresh) = setup();
    fresh.register(0, 16, guest(0x1000), 0, false).unwrap();
    let (new, _) = invocation(fresh.begin_irq(Edge::Start, &mut fresh_kernel).unwrap());
    assert_ne!(old, new);
    assert_eq!(
        fresh.returned(old, 0, &mut fresh_kernel),
        Err(Error::StaleToken)
    );
    assert_eq!(
        fresh.returned(new, 1, &mut fresh_kernel).unwrap(),
        Action::Complete
    );
}
