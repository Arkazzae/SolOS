use xbox::cpu::{Cpu, ESP, StepOutcome};
use xbox::dispatcher;
use xbox::memory::Memory;
use xbox::timers::{Clocks, MAX_DPCS, MAX_TIMERS, TimerError, Timers};

const HEAD: u32 = 0x8100_0000;
const OBJECTS: u32 = 0x20000;
const CODE: u32 = 0x10000;
const MARKER: u32 = OBJECTS + 0xff00;
const SIX_HOURS: u64 = 216_000_000_000;

fn setup(clocks: Clocks) -> (Timers, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(HEAD, 4096).unwrap();
    memory.map_virtual_zeroed(OBJECTS, 0x10000).unwrap();
    memory.map_virtual_zeroed(CODE, 4096).unwrap();
    let mut code = Vec::new();
    for index in 0..4u8 {
        code.extend([0x8b, 0x44, 0x24, 4 + index * 4, 0xa3]);
        code.extend((MARKER + u32::from(index) * 4).to_le_bytes());
    }
    code.extend([0xc2, 16, 0]);
    memory.write_bytes(CODE, &code).unwrap();
    let timers = Timers::new(&mut memory, HEAD, HEAD + 8, clocks).unwrap();
    (timers, memory)
}

fn timer(memory: &mut Memory, index: u32) -> u32 {
    let address = OBJECTS + index * 64;
    dispatcher::initialize_timer(memory, address, 0).unwrap();
    address
}

fn dpc(memory: &mut Memory, index: u32) -> u32 {
    let address = OBJECTS + 0x8000 + index * 32;
    dispatcher::initialize_dpc(memory, address, CODE, 0x1234_5678).unwrap();
    address
}

fn due(memory: &Memory, timer: u32) -> u64 {
    u64::from(memory.read32(timer + 16).unwrap())
        | (u64::from(memory.read32(timer + 20).unwrap()) << 32)
}

#[test]
fn ngb_six_hour_relative_timer_waits_until_expiry_and_delivers_only_a_queued_guest_call() {
    let initial_system = 0x1122_3344_5566_7788;
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 0,
        system_100ns: initial_system,
    });
    let timer = timer(&mut memory, 0);
    let dpc = dpc(&mut memory, 0);
    assert!(
        !timers
            .set_timer(&mut memory, timer, -(SIX_HOURS as i64), 0, dpc)
            .unwrap()
    );
    assert_eq!(due(&memory, timer), SIX_HOURS);
    assert_eq!(memory.read8(timer + 1).unwrap(), 0);
    assert_eq!(memory.read8(timer + 3).unwrap(), 1);
    assert_eq!(memory.read32(timer + 4).unwrap(), 0);
    assert_eq!(memory.read32(HEAD).unwrap(), timer + 24);
    assert_eq!(memory.read32(timer + 24).unwrap(), HEAD);
    let before = timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: SIX_HOURS - 1,
                system_100ns: initial_system + SIX_HOURS - 1,
            },
        )
        .unwrap();
    assert!(before.expired.is_empty());
    assert_eq!(timers.queued_dpc_count(), 0);
    let system = initial_system + SIX_HOURS;
    let expired = timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: SIX_HOURS,
                system_100ns: system,
            },
        )
        .unwrap();
    assert_eq!(expired.expired, [timer]);
    assert_eq!(expired.queued_dpcs, 1);
    assert_eq!(memory.read8(timer + 3).unwrap(), 0);
    assert_eq!(memory.read32(timer + 4).unwrap(), 1);
    assert_eq!(memory.read8(dpc + 2).unwrap(), 1);
    assert_eq!(memory.read32(MARKER).unwrap(), 0);
    let snapshot = timers.pending_dpcs(&memory).unwrap();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(timers.queued_dpc_count(), 1); // Inspection does not dequeue.
    let call = timers.take_dpc(&mut memory).unwrap().unwrap();
    assert_eq!(call, snapshot[0]);
    assert_eq!(call.argument1, system as u32);
    assert_eq!(call.argument2, (system >> 32) as u32);
    assert_eq!(memory.read8(dpc + 2).unwrap(), 0);
    assert_eq!(memory.read32(HEAD + 8).unwrap(), HEAD + 8);
    assert_eq!(memory.read32(MARKER).unwrap(), 0); // Dequeue is not callback execution.
    let sp = OBJECTS + 0xf000;
    for (index, value) in [
        0xf000_1234,
        call.dpc,
        call.context,
        call.argument1,
        call.argument2,
    ]
    .into_iter()
    .enumerate()
    {
        memory.write32(sp + index as u32 * 4, value).unwrap();
    }
    let mut cpu = Cpu::new(call.routine, sp);
    for _ in 0..9 {
        assert_eq!(cpu.step(&mut memory).unwrap(), StepOutcome::Continue);
    }
    assert_eq!(cpu.eip, 0xf000_1234);
    assert_eq!(cpu.regs[ESP], sp + 20);
    for (index, value) in [call.dpc, call.context, call.argument1, call.argument2]
        .into_iter()
        .enumerate()
    {
        assert_eq!(memory.read32(MARKER + index as u32 * 4).unwrap(), value);
    }
}

#[test]
fn alias_reinsertion_reports_old_inserted_state_and_cancellation_is_not_signaling() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 100,
        system_100ns: 1000,
    });
    let timer = timer(&mut memory, 0);
    assert!(!timers.set_timer(&mut memory, timer, -200, 0, 0).unwrap());
    let alias = 0x8000_0000 | memory.physical_address(timer).unwrap();
    assert!(timers.set_timer(&mut memory, alias, -400, 0, 0).unwrap());
    assert_eq!(timers.timer_count(), 1);
    assert_eq!(memory.read32(HEAD).unwrap(), alias + 24);
    assert_eq!(due(&memory, timer), 500);
    assert!(timers.cancel(&mut memory, timer).unwrap());
    assert!(!timers.cancel(&mut memory, alias).unwrap());
    assert_eq!(memory.read8(timer + 3).unwrap(), 0);
    assert_eq!(memory.read32(timer + 4).unwrap(), 0);
    assert_eq!(due(&memory, timer), 500);
    assert_eq!(memory.read32(HEAD).unwrap(), HEAD);
}

#[test]
fn absolute_timers_follow_system_clock_changes_while_relative_timers_use_interrupt_time() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 100,
        system_100ns: 1000,
    });
    let absolute = timer(&mut memory, 0);
    let relative = timer(&mut memory, 1);
    timers.set_timer(&mut memory, absolute, 2000, 0, 0).unwrap();
    timers
        .set_timer(&mut memory, relative, -1000, 0, 0)
        .unwrap();
    assert_eq!(due(&memory, absolute), 1100);
    assert_eq!(memory.read8(absolute + 1).unwrap(), 1);
    let advance = timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 200,
                system_100ns: 2500,
            },
        )
        .unwrap();
    assert_eq!(advance.expired, [absolute]);
    assert_eq!(memory.read8(relative + 3).unwrap(), 1);
    assert_eq!(due(&memory, relative), 1100);
    timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 300,
                system_100ns: 500,
            },
        )
        .unwrap();
    timers.set_timer(&mut memory, absolute, 1500, 0, 0).unwrap();
    assert_eq!(due(&memory, absolute), 1300);
    timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 400,
                system_100ns: 0,
            },
        )
        .unwrap();
    assert_eq!(due(&memory, absolute), 1900);
    assert_eq!(due(&memory, relative), 1100);
    assert_eq!(
        timers
            .advance_time(
                &mut memory,
                Clocks {
                    interrupt_100ns: 1100,
                    system_100ns: 700
                }
            )
            .unwrap()
            .expired,
        [relative]
    );
    assert_eq!(
        timers
            .advance_time(
                &mut memory,
                Clocks {
                    interrupt_100ns: 1200,
                    system_100ns: 1500
                }
            )
            .unwrap()
            .expired,
        [absolute]
    );
}

#[test]
fn already_due_timer_signals_now_without_inline_callback_or_cancellable_insertion() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 100,
        system_100ns: 1000,
    });
    let timer = timer(&mut memory, 0);
    let dpc = dpc(&mut memory, 0);
    assert!(!timers.set_timer(&mut memory, timer, 0, 0, dpc).unwrap());
    assert_eq!(due(&memory, timer), 0);
    assert_eq!(memory.read32(timer + 4).unwrap(), 1);
    assert_eq!(memory.read8(timer + 3).unwrap(), 0);
    assert!(!timers.cancel(&mut memory, timer).unwrap());
    assert_eq!(timers.queued_dpc_count(), 1);
    assert_eq!(memory.read32(MARKER).unwrap(), 0);
}

#[test]
fn periodic_rearming_coalesces_missed_intervals_and_never_duplicates_a_queued_dpc() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 0,
        system_100ns: 1000,
    });
    let timer = timer(&mut memory, 0);
    let dpc = dpc(&mut memory, 0);
    timers.set_timer(&mut memory, timer, -10, 2, dpc).unwrap();
    timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 10,
                system_100ns: 2000,
            },
        )
        .unwrap();
    assert_eq!(due(&memory, timer), 20010);
    assert_eq!(memory.read8(timer + 3).unwrap(), 1);
    assert_eq!(memory.read32(timer + 4).unwrap(), 1);
    timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 100000,
                system_100ns: 3000,
            },
        )
        .unwrap();
    assert_eq!(due(&memory, timer), 120000);
    assert_eq!(timers.queued_dpc_count(), 1);
    assert_eq!(
        timers.take_dpc(&mut memory).unwrap().unwrap().argument1,
        2000
    );
    timers
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 120000,
                system_100ns: 4000,
            },
        )
        .unwrap();
    assert_eq!(timers.pending_dpcs(&memory).unwrap()[0].argument1, 4000);
    assert!(timers.cancel(&mut memory, timer).unwrap());
    assert_eq!(timers.queued_dpc_count(), 1); // Cancellation cannot retract already queued work.
}

#[test]
fn dpc_alias_is_queued_once_and_original_captured_system_arguments_survive_duplicates() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    });
    let dpc = dpc(&mut memory, 0);
    let alias = 0x8000_0000 | memory.physical_address(dpc).unwrap();
    assert!(
        timers
            .queue_dpc(&mut memory, dpc, 0x1122_3344, 0x5566_7788)
            .unwrap()
    );
    assert!(!timers.queue_dpc(&mut memory, alias, 9, 10).unwrap());
    assert_eq!(timers.queued_dpc_count(), 1);
    let call = timers.take_dpc(&mut memory).unwrap().unwrap();
    assert_eq!((call.argument1, call.argument2), (0x1122_3344, 0x5566_7788));
    assert_eq!(memory.read8(dpc + 2).unwrap(), 0);
    assert!(timers.queue_dpc(&mut memory, alias, 9, 10).unwrap());
    assert_eq!(timers.take_dpc(&mut memory).unwrap().unwrap().dpc, alias);
}

#[test]
fn minimum_signed_due_time_is_a_far_future_unsigned_deadline_and_overflow_is_explicit() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    });
    let timer = timer(&mut memory, 0);
    timers
        .set_timer(&mut memory, timer, i64::MIN, 0, 0)
        .unwrap();
    assert_eq!(due(&memory, timer), 1u64 << 63);
    assert!(
        timers
            .advance_time(
                &mut memory,
                Clocks {
                    interrupt_100ns: 1,
                    system_100ns: 1
                }
            )
            .unwrap()
            .expired
            .is_empty()
    );
    assert_eq!(
        timers
            .advance_time(
                &mut memory,
                Clocks {
                    interrupt_100ns: 1u64 << 63,
                    system_100ns: 2
                }
            )
            .unwrap()
            .expired,
        [timer]
    );
    let clocks = Clocks {
        interrupt_100ns: u64::MAX - 5,
        system_100ns: 0,
    };
    let (mut timers, mut memory) = setup(clocks);
    let timer = self::timer(&mut memory, 0);
    assert_eq!(
        timers.set_timer(&mut memory, timer, -10, 0, 0),
        Err(TimerError::ClockOverflow)
    );
    assert_eq!(timers.clocks(), clocks);
    assert_eq!(memory.read8(timer + 3).unwrap(), 0);
    assert_eq!(
        timers.advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 0,
                system_100ns: 0
            }
        ),
        Err(TimerError::NonmonotonicInterruptTime)
    );
    assert_eq!(
        timers.set_timer(&mut memory, timer, -1, -1, 0),
        Err(TimerError::Invalid("negative timer period"))
    );
}

#[test]
fn invalid_pointer_or_corrupt_state_never_partially_inserts_or_advances_time() {
    let clocks = Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    };
    let (mut timers, mut memory) = setup(clocks);
    let timer = timer(&mut memory, 0);
    assert!(
        timers
            .set_timer(&mut memory, timer, -10, 0, 0xdead_0000)
            .is_err()
    );
    assert!(
        timers
            .set_timer(&mut memory, OBJECTS + 0xfff0, -10, 0, 0)
            .is_err()
    );
    assert_eq!(memory.read8(timer + 3).unwrap(), 0);
    assert_eq!(timers.timer_count(), 0);
    timers.set_timer(&mut memory, timer, -10, 0, 0).unwrap();
    memory.write32(timer + 24, 0xdead_0000).unwrap();
    assert!(matches!(
        timers.advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 10,
                system_100ns: 10
            }
        ),
        Err(TimerError::CorruptState(_))
    ));
    assert_eq!(timers.clocks(), clocks);
    assert_eq!(memory.read8(timer + 3).unwrap(), 1);
    assert_eq!(memory.read32(timer + 4).unwrap(), 0);
}

#[test]
fn unsupported_waiters_are_reported_atomically_instead_of_being_silently_left_asleep() {
    let clocks = Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    };
    let (mut timers, mut memory) = setup(clocks);
    let timer = timer(&mut memory, 0);
    let dpc = dpc(&mut memory, 0);
    timers.set_timer(&mut memory, timer, -10, 0, dpc).unwrap();
    memory.write32(timer + 8, OBJECTS + 0x500).unwrap();
    assert_eq!(
        timers.advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 10,
                system_100ns: 10
            }
        ),
        Err(TimerError::UnsupportedWaiters(timer))
    );
    assert_eq!(timers.clocks(), clocks);
    assert_eq!(memory.read8(timer + 3).unwrap(), 1);
    assert_eq!(memory.read32(timer + 4).unwrap(), 0);
    assert_eq!(timers.queued_dpc_count(), 0);
}

#[test]
fn bounded_queues_reject_new_objects_without_partial_guest_or_clock_changes() {
    let (mut timers, mut memory) = setup(Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    });
    assert!(
        Timers::with_limits(
            &mut memory,
            HEAD,
            HEAD + 8,
            timers.clocks(),
            MAX_TIMERS + 1,
            MAX_DPCS
        )
        .is_err()
    );
    timers = Timers::with_limits(&mut memory, HEAD, HEAD + 8, timers.clocks(), 2, 2).unwrap();
    for index in 0..2 {
        let dpc = dpc(&mut memory, index);
        timers.queue_dpc(&mut memory, dpc, index, 0).unwrap();
    }
    let extra_dpc = dpc(&mut memory, 2);
    assert_eq!(
        timers.queue_dpc(&mut memory, extra_dpc, 0, 0),
        Err(TimerError::LimitExceeded("DPC"))
    );
    assert_eq!(memory.read8(extra_dpc + 2).unwrap(), 0);
    assert_eq!(timers.queued_dpc_count(), 2);
    for index in 0..2 {
        let timer = timer(&mut memory, index);
        timers.set_timer(&mut memory, timer, -100, 0, 0).unwrap();
    }
    let extra_timer = timer(&mut memory, 2);
    assert_eq!(
        timers.set_timer(&mut memory, extra_timer, -100, 0, 0),
        Err(TimerError::LimitExceeded("timer"))
    );
    assert_eq!(memory.read8(extra_timer + 3).unwrap(), 0);
    assert_eq!(timers.timer_count(), 2);
}

#[test]
fn readonly_dpc_prevents_partial_expiry_and_dequeue_updates() {
    let clocks = Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    };
    let (mut timers, mut memory) = setup(clocks);
    let timer = timer(&mut memory, 0);
    let dpc = dpc(&mut memory, 0);
    timers.set_timer(&mut memory, timer, -10, 0, dpc).unwrap();
    let dpc_page = dpc & !4095;
    memory
        .protect_user_pages(dpc_page, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    let advanced = Clocks {
        interrupt_100ns: 10,
        system_100ns: 10,
    };
    assert!(timers.advance_time(&mut memory, advanced).is_err());
    assert_eq!(timers.clocks(), clocks);
    assert_eq!(memory.read8(timer + 3).unwrap(), 1);
    assert_eq!(memory.read32(timer + 4).unwrap(), 0);
    assert_eq!(memory.read8(dpc + 2).unwrap(), 0);
    assert_eq!(timers.queued_dpc_count(), 0);
    memory
        .protect_user_pages(dpc_page, 4096, xbox::memory::UserProtection::ReadWrite)
        .unwrap();
    timers.advance_time(&mut memory, advanced).unwrap();
    memory
        .protect_user_pages(dpc_page, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    assert!(timers.take_dpc(&mut memory).is_err());
    assert_eq!(timers.queued_dpc_count(), 1);
    assert_eq!(memory.read8(dpc + 2).unwrap(), 1);
    assert_eq!(memory.read32(HEAD + 8).unwrap(), dpc + 4);
}

#[test]
fn unexpired_timer_still_checks_guest_writability_before_advancing_clocks() {
    let initial = Clocks {
        interrupt_100ns: 0,
        system_100ns: 0,
    };
    let next = Clocks {
        interrupt_100ns: 1,
        system_100ns: 1,
    };
    let (mut timers, mut memory) = setup(initial);
    let at = timer(&mut memory, 0);
    timers.set_timer(&mut memory, at, -100, 0, 0).unwrap();
    memory
        .protect_user_pages(OBJECTS, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    assert!(matches!(
        timers.advance_time(&mut memory, next),
        Err(TimerError::Memory(_))
    ));
    assert_eq!(timers.clocks(), initial);
    assert_eq!(due(&memory, at), 100);
    memory
        .protect_user_pages(OBJECTS, 4096, xbox::memory::UserProtection::ReadWrite)
        .unwrap();
    assert!(
        timers
            .advance_time(&mut memory, next)
            .unwrap()
            .expired
            .is_empty()
    );
    assert_eq!(timers.clocks(), next);
}
