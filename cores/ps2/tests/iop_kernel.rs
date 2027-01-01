use ps2::iop::{Bus, Iop};
use ps2::iop_kernel::*;

fn config(priority: u32) -> ThreadConfig {
    ThreadConfig {
        entry: 0x1000,
        gp: 0x9870,
        stack_base: 0x10000,
        stack_size: 0x400,
        priority,
        attr: TH_C,
        option: 0x55,
    }
}
fn thread(k: &mut Kernel, priority: u32) -> ThreadId {
    let id = k.create_thread(config(priority)).unwrap();
    k.start_thread(id, 0x1234, 0x2000).unwrap();
    id
}
fn finish(k: &mut Kernel, d: Dispatch) {
    k.exit_thread(false).unwrap();
    k.return_context(d).unwrap();
}
fn sem_wait(k: &mut Kernel, s: SemaphoreId) -> ThreadId {
    let d = k.dispatch().unwrap();
    let id = d.thread_id;
    assert_eq!(k.wait_semaphore(s), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    id
}

#[test]
fn runnable_hint_tracks_interrupt_wakes_with_context_checked_out() {
    let mut k = Kernel::new();
    let t = thread(&mut k, 126);
    let d = k.dispatch().unwrap();
    assert!(k.has_runnable_thread());
    assert_eq!(k.sleep_thread(), CallOutcome::Blocked);
    assert!(!k.has_runnable_thread());
    k.wakeup_thread_interrupt(t).unwrap();
    assert!(k.has_runnable_thread());
    k.suspend_thread(t).unwrap();
    assert!(!k.has_runnable_thread());
    k.return_context(d).unwrap();
    k.resume_thread(t).unwrap();
    assert!(k.has_runnable_thread());
    k.terminate_thread(t).unwrap();
    assert!(!k.has_runnable_thread());
}

#[test]
fn real_context_start_uses_allocated_stack_gp_argument_and_post_rfe_status() {
    let mut k = Kernel::new();
    let mut c = config(0);
    c.attr |= TH_UMODE;
    let id = k.create_thread(c).unwrap();
    assert_eq!(k.thread_status(id).unwrap().status_bits, THS_DORMANT);
    k.start_thread(id, 0xabcdef01, 0x2000).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, id);
    assert_eq!(d.context.pc, 0x1000);
    assert_eq!(d.context.next_pc, 0x1004);
    assert_eq!(d.context.r[4], 0xabcdef01);
    assert_eq!(d.context.r[28], 0x9870);
    assert_eq!(d.context.r[29], 0x103e0);
    assert_eq!(d.context.r[30], 0x103e0);
    assert_eq!(d.context.r[31], 0x2000);
    assert_eq!(d.context.status, 0x403);
    assert_eq!(d.context.pending_load(), None);
    assert_eq!(k.current_thread(), Some(id));
    assert!(k.dispatch().is_none());
    k.return_context(d).unwrap();
    assert_eq!(k.thread_status(id).unwrap().status_bits, THS_READY);
}
#[test]
fn invalid_thread_configuration_and_lifecycle_errors_are_atomic() {
    let mut k = Kernel::new();
    for (c, e) in [
        (
            ThreadConfig {
                attr: 1,
                ..config(1)
            },
            KE_ILLEGAL_ATTR,
        ),
        (
            ThreadConfig {
                priority: 127,
                ..config(1)
            },
            KE_ILLEGAL_PRIORITY,
        ),
        (
            ThreadConfig {
                entry: 0x1001,
                ..config(1)
            },
            KE_ILLEGAL_ENTRY,
        ),
        (
            ThreadConfig {
                stack_size: 0x120,
                ..config(1)
            },
            KE_ILLEGAL_STACK_SIZE,
        ),
        (
            ThreadConfig {
                stack_base: u32::MAX - 15,
                ..config(1)
            },
            KE_ILLEGAL_STACK_SIZE,
        ),
    ] {
        assert_eq!(k.create_thread(c), Err(e));
        assert_eq!(k.thread_ids().count(), 0);
    }
    let id = k.create_thread(config(10)).unwrap();
    assert_eq!(id, 1);
    assert_eq!(k.start_thread(id, 0, 1), Err(KE_ILLEGAL_ENTRY));
    assert_eq!(k.thread_status(id).unwrap().state, ThreadState::Dormant);
    assert_eq!(k.start_thread(0, 0, 0), Err(KE_ILLEGAL_THID));
    k.start_thread(id, 0, 0x2000).unwrap();
    assert_eq!(k.start_thread(id, 0, 0x2000), Err(KE_NOT_DORMANT));
    assert_eq!(k.delete_thread(id), Err(KE_NOT_DORMANT));
    assert_eq!(k.change_priority(id, 127), Err(KE_ILLEGAL_PRIORITY));
    assert_eq!(k.thread_status(id).unwrap().priority, 10);
    assert_eq!(k.thread_status(900), Err(KE_UNKNOWN_THID));
    assert_eq!(k.sleep_thread(), CallOutcome::Completed(KE_ILLEGAL_CONTEXT));
}
#[test]
fn priority_fifo_preserves_current_position_until_explicit_yield() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 20);
    let b = thread(&mut k, 20);
    let high = thread(&mut k, 5);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, high);
    finish(&mut k, d);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    k.yield_current().unwrap();
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, b);
    finish(&mut k, d);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
}
#[test]
fn high_priority_preemption_does_not_put_the_preempted_peer_at_the_back() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 20);
    let b = thread(&mut k, 20);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    let h = thread(&mut k, 1);
    assert!(k.should_preempt());
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, h);
    finish(&mut k, d);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    k.rotate_ready_queue(0).unwrap();
    k.return_context(d).unwrap();
    assert_eq!(k.dispatch().unwrap().thread_id, b);
}
#[test]
fn rotating_a_different_priority_rotates_only_that_ready_queue() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 20);
    let b = thread(&mut k, 20);
    let h = thread(&mut k, 5);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, h);
    k.rotate_ready_queue(20).unwrap();
    assert!(!k.should_preempt());
    finish(&mut k, d);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, b);
    finish(&mut k, d);
    assert_eq!(k.dispatch().unwrap().thread_id, a);
}
#[test]
fn changing_ready_priority_and_restoring_initial_priority_on_restart() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 20);
    let b = thread(&mut k, 30);
    k.change_priority(b, 10).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, b);
    finish(&mut k, d);
    assert_eq!(k.change_priority(b, 1), Err(KE_DORMANT));
    k.start_thread(b, 0, 0x2000).unwrap();
    assert_eq!(k.thread_status(b).unwrap().priority, 30);
    assert_eq!(k.dispatch().unwrap().thread_id, a);
}
#[test]
fn exit_delete_returns_the_stack_to_its_allocator_only_after_context_return() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 20);
    let d = k.dispatch().unwrap();
    k.exit_thread(true).unwrap();
    assert_eq!(k.thread_status(id).unwrap().state, ThreadState::Dormant);
    assert!(k.take_deleted_thread().is_none());
    k.return_context(d).unwrap();
    assert_eq!(k.thread_status(id), Err(KE_UNKNOWN_THID));
    assert_eq!(k.take_deleted_thread(), Some(config(20)));
    assert!(k.take_deleted_thread().is_none());
    let id = k.create_thread(config(20)).unwrap();
    k.delete_thread(id).unwrap();
    assert_eq!(k.take_deleted_thread(), Some(config(20)));
}
#[test]
fn sleeping_consumes_accumulated_wakeups_and_then_blocks() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let b = thread(&mut k, 20);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    assert_eq!(k.wakeup_thread(a), Err(KE_ILLEGAL_THID));
    k.wakeup_thread(b).unwrap();
    k.wakeup_thread(b).unwrap();
    assert_eq!(k.thread_status(b).unwrap().wakeup_count, 2);
    finish(&mut k, d);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, b);
    assert_eq!(k.sleep_thread(), CallOutcome::Completed(0));
    assert_eq!(k.sleep_thread(), CallOutcome::Completed(0));
    assert_eq!(k.sleep_thread(), CallOutcome::Blocked);
    assert_eq!(k.thread_status(b).unwrap().status_bits, THS_WAIT);
    k.return_context(d).unwrap();
    assert!(k.dispatch().is_none());
    k.wakeup_thread(b).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, b);
    assert_eq!(d.context.r[2], 0);
    assert_eq!(
        d.completion,
        Some(Completion {
            result: 0,
            event_bits: None
        })
    );
}
#[test]
fn completion_while_context_is_checked_out_survives_return() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let s = k.create_semaphore(0, 0, 0, 1).unwrap();
    let mut d = k.dispatch().unwrap();
    d.context.r[2] = 0xdeadbeef;
    assert_eq!(k.wait_semaphore(s), CallOutcome::Blocked);
    k.signal_semaphore(s).unwrap();
    assert_eq!(k.thread_status(id).unwrap().state, ThreadState::Ready);
    assert!(k.dispatch().is_none());
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.context.r[2], 0);
    assert_eq!(d.completion.unwrap().result, 0);
}
#[test]
fn sleep_can_be_woken_by_external_event_before_its_context_is_returned() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let d = k.dispatch().unwrap();
    assert_eq!(k.sleep_thread(), CallOutcome::Blocked);
    assert_eq!(k.wakeup_thread(id), Err(KE_ILLEGAL_THID));
    k.wakeup_thread_interrupt(id).unwrap();
    k.return_context(d).unwrap();
    assert_eq!(k.dispatch().unwrap().thread_id, id);
}

#[test]
fn interrupt_wakeup_can_credit_current_thread_and_counter_matches_u16_storage() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let _d = k.dispatch().unwrap();
    assert_eq!(k.wakeup_thread(0), Err(KE_ILLEGAL_THID));
    assert_eq!(k.wakeup_thread_interrupt(0), Err(KE_ILLEGAL_THID));
    k.wakeup_thread_interrupt(id).unwrap();
    assert_eq!(k.cancel_wakeup(0), Ok(1));
    for _ in 0..65536 {
        k.wakeup_thread_interrupt(id).unwrap();
    }
    assert_eq!(k.cancel_wakeup(id), Ok(0));
    assert_eq!(k.sleep_thread(), CallOutcome::Blocked);
}
#[test]
fn suspend_and_wait_are_orthogonal_and_granted_tokens_are_not_lost() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let s = k.create_semaphore(0, 0, 0, 1).unwrap();
    assert_eq!(sem_wait(&mut k, s), id);
    k.suspend_thread(id).unwrap();
    assert_eq!(
        k.thread_status(id).unwrap().status_bits,
        THS_WAIT | THS_SUSPEND
    );
    k.signal_semaphore(s).unwrap();
    assert_eq!(k.semaphore_status(s).unwrap().current, 0);
    assert_eq!(k.thread_status(id).unwrap().status_bits, THS_SUSPEND);
    assert!(k.dispatch().is_none());
    k.resume_thread(id).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, id);
    finish(&mut k, d);
    assert_eq!(k.resume_thread(id), Err(KE_DORMANT));
}
#[test]
fn native_self_suspend_stops_until_resume_and_does_not_report_run_suspend() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let d = k.dispatch().unwrap();
    k.suspend_thread(0).unwrap();
    assert!(k.should_preempt());
    assert_eq!(k.thread_status(id).unwrap().status_bits, THS_SUSPEND);
    k.return_context(d).unwrap();
    assert!(k.dispatch().is_none());
    k.resume_thread(id).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, id);
    assert_eq!(k.resume_thread(id), Err(KE_NOT_SUSPEND));
}
#[test]
fn semaphore_fifo_priority_and_interrupt_priority_attribute_are_distinct() {
    for (attr, expected_b) in [
        (0, false),
        (SA_THPRI, true),
        (SA_IHTHPRI, false),
        (SA_THPRI | SA_IHTHPRI, true),
    ] {
        let mut k = Kernel::new();
        let a = thread(&mut k, 20);
        let b = thread(&mut k, 30);
        let s = k.create_semaphore(attr, 7, 0, 1).unwrap();
        assert_eq!(sem_wait(&mut k, s), a);
        assert_eq!(sem_wait(&mut k, s), b);
        k.change_priority(b, 1).unwrap();
        k.signal_semaphore(s).unwrap();
        assert_eq!(k.semaphore_status(s).unwrap().waiters, 1);
        let d = k.dispatch().unwrap();
        assert_eq!(d.thread_id, if expected_b { b } else { a });
        assert_eq!(d.context.r[2], 0);
    }
}
#[test]
fn priority_waiter_reinsertion_keeps_fifo_among_new_equal_priority_peers() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let b = thread(&mut k, 20);
    let s = k.create_semaphore(SA_THPRI, 0, 0, 1).unwrap();
    sem_wait(&mut k, s);
    sem_wait(&mut k, s);
    k.change_priority(a, 20).unwrap();
    k.signal_semaphore(s).unwrap();
    assert_eq!(k.dispatch().unwrap().thread_id, b);
}
#[test]
fn semaphore_poll_overflow_deletion_and_wrong_handle_have_real_error_results() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let s = k.create_semaphore(0, 7, 1, 1).unwrap();
    assert_eq!(k.signal_semaphore(s), Err(KE_SEMA_OVF));
    k.poll_semaphore(s).unwrap();
    assert_eq!(k.poll_semaphore(s), Err(KE_SEMA_ZERO));
    assert_eq!(sem_wait(&mut k, s), a);
    k.delete_semaphore(s).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.context.r[2], KE_WAIT_DELETE as u32);
    assert_eq!(d.completion.unwrap().result, KE_WAIT_DELETE);
    assert_eq!(k.poll_semaphore(a), Err(KE_UNKNOWN_SEMID));
    assert_eq!(k.delete_semaphore(s), Err(KE_UNKNOWN_SEMID));
    assert_eq!(k.create_semaphore(2, 0, 0, 1), Err(KE_ILLEGAL_ATTR));
    assert_eq!(k.create_semaphore(0, 0, 2, 1), Err(KE_ILLEGAL_SIZE));
}
#[test]
fn release_and_terminate_waiters_remove_object_queue_and_deadline_entries() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let b = thread(&mut k, 20);
    let s = k.create_semaphore(0, 0, 0, 1).unwrap();
    sem_wait(&mut k, s);
    sem_wait(&mut k, s);
    k.release_wait(a).unwrap();
    k.terminate_thread(b).unwrap();
    assert_eq!(k.semaphore_status(s).unwrap().waiters, 0);
    k.signal_semaphore(s).unwrap();
    assert_eq!(k.semaphore_status(s).unwrap().current, 1);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    assert_eq!(d.context.r[2], KE_RELEASE_WAIT as u32);
    assert_eq!(k.release_wait(b), Err(KE_NOT_WAIT));
    assert_eq!(k.thread_status(b).unwrap().state, ThreadState::Dormant);
}
#[test]
fn event_or_and_clear_use_full_preclear_snapshot_and_clear_all_bits() {
    let mut k = Kernel::new();
    let e = k.create_event(EA_MULTI, 7, 0xa5).unwrap();
    assert_eq!(k.poll_event(e, 0x81, 0), Ok(0xa5));
    assert_eq!(k.poll_event(e, 0x0c, WEF_OR), Ok(0xa5));
    assert_eq!(k.poll_event(e, 0x0c, 0), Err(KE_EVF_COND));
    assert_eq!(k.poll_event(e, 1, WEF_CLEAR), Ok(0xa5));
    assert_eq!(k.event_status(e).unwrap().current, 0);
    k.set_event(e, 0xff).unwrap();
    k.clear_event(e, 0xf0).unwrap();
    assert_eq!(k.event_status(e).unwrap().current, 0xf0);
    assert_eq!(k.poll_event(e, 0, 0), Err(KE_EVF_ILPAT));
    assert_eq!(k.poll_event(e, 1, 2), Err(KE_ILLEGAL_MODE));
}
#[test]
fn single_waiter_constraint_is_checked_before_the_new_event_match() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let b = thread(&mut k, 20);
    let e = k.create_event(0, 0, 2).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    assert_eq!(k.wait_event(e, 1, 0), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, b);
    assert_eq!(k.wait_event(e, 2, 0), CallOutcome::Completed(KE_EVF_MULTI));
    assert_eq!(k.poll_event(e, 2, 0), Err(KE_EVF_MULTI));
    k.set_event(e, 1).unwrap();
    assert!(k.should_preempt());
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    assert_eq!(d.completion.unwrap().event_bits, Some(3));
}
#[test]
fn event_multi_fifo_clear_prevents_later_wakeup_and_pending_output_survives_checkout() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let b = thread(&mut k, 20);
    let e = k.create_event(EA_MULTI, 0, 0).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(k.wait_event(e, 1, WEF_CLEAR), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(k.wait_event(e, 1, 0), CallOutcome::Blocked);
    k.set_event(e, 0x81).unwrap();
    assert_eq!(k.event_status(e).unwrap().current, 0);
    assert_eq!(k.event_status(e).unwrap().waiters, 1);
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    assert_eq!(d.completion.unwrap().event_bits, Some(0x81));
    finish(&mut k, d);
    assert!(k.dispatch().is_none());
    k.set_event(e, 1).unwrap();
    assert_eq!(k.dispatch().unwrap().thread_id, b);
}
#[test]
fn event_mode_comes_from_mode_not_bit_pattern_and_immediate_output_can_be_marshaled() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let e = k.create_event(EA_MULTI, 0, 0).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(k.wait_event(e, 0x10, 0), CallOutcome::Blocked);
    k.set_event(e, 0x90).unwrap();
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.completion.unwrap().event_bits, Some(0x90));
    assert_eq!(k.event_status(e).unwrap().current, 0x90);
    assert_eq!(k.wait_event(e, 0x10, WEF_CLEAR), CallOutcome::Completed(0));
    assert_eq!(
        k.take_completion(id).unwrap(),
        Some(Completion {
            result: 0,
            event_bits: Some(0x90)
        })
    );
    assert_eq!(k.event_status(e).unwrap().current, 0);
}
#[test]
fn deleting_event_releases_all_waiters_with_wait_delete_not_success() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let e = k.create_event(EA_MULTI, 0, 0).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(k.wait_event(e, 1, 0), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    k.delete_event(e).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    assert_eq!(d.context.r[2], KE_WAIT_DELETE as u32);
    assert_eq!(d.completion.unwrap().event_bits, None);
    assert_eq!(k.event_status(e), Err(KE_UNKNOWN_EVFID));
}
#[test]
fn delay_deadlines_are_emulated_monotonic_and_fifo_at_equal_deadlines() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 10);
    let b = thread(&mut k, 10);
    let d = k.dispatch().unwrap();
    assert_eq!(k.delay_ticks(7), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(k.delay_ticks(7), CallOutcome::Blocked);
    k.return_context(d).unwrap();
    assert_eq!(k.next_deadline(), Some(7));
    k.advance_to(6).unwrap();
    assert!(k.dispatch().is_none());
    assert_eq!(
        k.advance_to(5),
        Err(ClockError::Reversed {
            current: 6,
            requested: 5
        })
    );
    assert_eq!(k.now(), 6);
    k.advance_ticks(1).unwrap();
    assert_eq!(k.next_deadline(), None);
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, a);
    finish(&mut k, d);
    assert_eq!(k.dispatch().unwrap().thread_id, b);
}
#[test]
fn released_and_terminated_delays_cannot_wake_reused_threads() {
    let mut k = Kernel::new();
    let a = thread(&mut k, 0);
    let b = thread(&mut k, 126);
    for ticks in [3, 5] {
        let d = k.dispatch().unwrap();
        assert_eq!(k.delay_ticks(ticks), CallOutcome::Blocked);
        k.return_context(d).unwrap();
    }
    k.release_wait(a).unwrap();
    assert_eq!(k.next_deadline(), Some(5));
    k.terminate_thread(b).unwrap();
    assert_eq!(k.next_deadline(), None);
    k.start_thread(b, 0, 0x2000).unwrap();
    for id in [a, b] {
        let d = k.dispatch().unwrap();
        assert_eq!(d.thread_id, id);
        assert_eq!(k.delay_ticks(9), CallOutcome::Blocked);
        k.return_context(d).unwrap();
    }
    k.advance_to(5).unwrap();
    assert!(k.dispatch().is_none());
    assert_eq!(k.next_deadline(), Some(9));
    k.advance_to(9).unwrap();
    k.suspend_thread(a).unwrap();
    assert_eq!(k.dispatch().unwrap().thread_id, b);
}
#[test]
fn delayed_suspended_thread_stays_suspended_and_clock_overflow_is_atomic() {
    let mut k = Kernel::new();
    let id = thread(&mut k, 10);
    let d = k.dispatch().unwrap();
    assert_eq!(k.delay_ticks(2), CallOutcome::Blocked);
    k.suspend_thread(id).unwrap();
    k.return_context(d).unwrap();
    k.advance_to(2).unwrap();
    assert!(k.dispatch().is_none());
    assert_eq!(k.thread_status(id).unwrap().status_bits, THS_SUSPEND);
    k.resume_thread(id).unwrap();
    let d = k.dispatch().unwrap();
    assert_eq!(d.thread_id, id);
    k.advance_to(u64::MAX).unwrap();
    assert_eq!(k.delay_ticks(1), CallOutcome::Completed(KE_ILLEGAL_SIZE));
    assert_eq!(k.advance_ticks(1), Err(ClockError::Overflow));
    assert_eq!(k.now(), u64::MAX);
}
struct Ram(Vec<u8>);
impl Bus for Ram {
    type Error = ();
    fn read8(&mut self, a: u32) -> Result<u8, ()> {
        self.0.get(a as usize).copied().ok_or(())
    }
    fn read16(&mut self, a: u32) -> Result<u16, ()> {
        Ok(u16::from_le_bytes(
            self.0
                .get(a as usize..a as usize + 2)
                .ok_or(())?
                .try_into()
                .unwrap(),
        ))
    }
    fn read32(&mut self, a: u32) -> Result<u32, ()> {
        Ok(u32::from_le_bytes(
            self.0
                .get(a as usize..a as usize + 4)
                .ok_or(())?
                .try_into()
                .unwrap(),
        ))
    }
    fn write8(&mut self, a: u32, v: u8) -> Result<(), ()> {
        *self.0.get_mut(a as usize).ok_or(())? = v;
        Ok(())
    }
    fn write16(&mut self, a: u32, v: u16) -> Result<(), ()> {
        self.0
            .get_mut(a as usize..a as usize + 2)
            .ok_or(())?
            .copy_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn write32(&mut self, a: u32, v: u32) -> Result<(), ()> {
        self.0
            .get_mut(a as usize..a as usize + 4)
            .ok_or(())?
            .copy_from_slice(&v.to_le_bytes());
        Ok(())
    }
}
#[test]
fn actual_iop_load_and_branch_delay_survive_scheduler_context_roundtrips() {
    let mut ram = Ram(vec![0; 0x2000]);
    for (a, v) in [
        (0x20, 99),
        (0x1000, 0x8c010020),
        (0x1004, 0x24220001),
        (0x1008, 0x10000001),
        (0x100c, 0x24030007),
        (0x1010, 0),
    ] {
        ram.write32(a, v).unwrap();
    }
    let mut k = Kernel::new();
    thread(&mut k, 10);
    let mut d = k.dispatch().unwrap();
    assert_eq!(d.context.step(&mut ram).exception, None);
    assert_eq!(d.context.pending_load(), Some((1, 99)));
    let cloned: Iop = d.context.clone();
    assert_eq!(cloned.pending_load(), Some((1, 99)));
    k.return_context(d).unwrap();
    let mut d = k.dispatch().unwrap();
    assert_eq!(d.context.step(&mut ram).exception, None);
    assert_eq!(d.context.r[2], 1);
    assert_eq!(d.context.r[1], 99);
    d.context.step(&mut ram);
    assert!(d.context.in_delay_slot());
    k.return_context(d).unwrap();
    let mut d = k.dispatch().unwrap();
    assert!(d.context.in_delay_slot());
    d.context.step(&mut ram);
    assert_eq!(d.context.r[3], 7);
    assert_eq!(d.context.pc, 0x1010);
    assert!(!d.context.in_delay_slot());
}
