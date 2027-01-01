// Dispatcher objects a thread waits on: events set by threads and service
// routines, polls, timeouts and delays in virtual time, WaitAny and WaitAll,
// and the service routine frame the kernel runs an interrupt in.
use xbox::cpu::{Cpu, EAX, ECX, ESP};
use xbox::kernel::{INTERRUPT_RETURN, Kernel, KernelOutcome, ObjectKind};
use xbox::memory::Memory;
use xbox::timers::Clocks;

const STATUS_TIMEOUT: u32 = 0x102;
const SCRATCH: u32 = 0x12000;
const ZERO: u32 = 0x12100;
const RELATIVE_1000: u32 = 0x12108;

fn kernel() -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x10000, 0x8000).unwrap();
    memory.map_zeroed(0x0300_0000, 0x10000).unwrap();
    memory.enable_nv2a();
    let cpu = Cpu::new(0x10000, 0x0300_fff0);
    let kernel = Kernel::new(&mut memory, cpu, 0x0301_0000, 0x0300_0000).unwrap();
    memory.write32(RELATIVE_1000, (-1000i64) as u32).unwrap();
    memory
        .write32(RELATIVE_1000 + 4, ((-1000i64) >> 32) as u32)
        .unwrap();
    (kernel, memory)
}

fn call(
    kernel: &mut Kernel,
    memory: &mut Memory,
    ordinal: u32,
    arguments: &[u32],
) -> KernelOutcome {
    let sp = kernel.cpu.regs[ESP] - (arguments.len() as u32 + 1) * 4;
    memory.write32(sp, 0x10400).unwrap();
    for (index, &value) in arguments.iter().enumerate() {
        memory.write32(sp + (index as u32 + 1) * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = sp;
    kernel.dispatch(ordinal, memory).unwrap()
}

fn returned(kernel: &mut Kernel, memory: &mut Memory, ordinal: u32, arguments: &[u32]) -> u32 {
    assert_eq!(
        call(kernel, memory, ordinal, arguments),
        KernelOutcome::Continue
    );
    kernel.cpu.regs[EAX]
}

/// A KEVENT the way titles initialise one in place.
fn event(memory: &mut Memory, address: u32, kind: u8, signaled: bool) {
    memory.write32(address, u32::from(kind) | 4 << 16).unwrap();
    memory.write32(address + 4, u32::from(signaled)).unwrap();
    memory.write32(address + 8, address + 8).unwrap();
    memory.write32(address + 12, address + 8).unwrap();
}

#[test]
fn synchronization_events_are_taken_by_a_wait_and_notification_events_stay_set() {
    let (mut kernel, mut memory) = kernel();
    let sync = SCRATCH;
    let notification = SCRATCH + 0x20;
    event(&mut memory, sync, 1, false);
    event(&mut memory, notification, 0, false);
    // KeWaitForSingleObject with a zero timeout polls.
    assert_eq!(
        returned(&mut kernel, &mut memory, 159, &[sync, 0, 0, 0, ZERO]),
        STATUS_TIMEOUT
    );
    // KeSetEvent returns the previous state.
    assert_eq!(returned(&mut kernel, &mut memory, 145, &[sync, 1, 0]), 0);
    assert_eq!(returned(&mut kernel, &mut memory, 145, &[sync, 1, 0]), 1);
    assert_eq!(
        returned(&mut kernel, &mut memory, 159, &[sync, 0, 0, 0, ZERO]),
        0
    );
    assert_eq!(memory.read32(sync + 4), Ok(0));
    returned(&mut kernel, &mut memory, 145, &[notification, 1, 0]);
    for _ in 0..2 {
        assert_eq!(
            returned(
                &mut kernel,
                &mut memory,
                159,
                &[notification, 0, 0, 0, ZERO]
            ),
            0
        );
    }
    assert_eq!(memory.read32(notification + 4), Ok(1));
    // Objects whose wait rules are not implemented stop the run.
    memory.write32(SCRATCH + 0x40, 5).unwrap(); // A semaphore header.
    let sp = kernel.cpu.regs[ESP] - 24;
    for (index, value) in [0x10400, SCRATCH + 0x40, 0, 0, 0, ZERO]
        .into_iter()
        .enumerate()
    {
        memory.write32(sp + index as u32 * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = sp;
    assert!(kernel.dispatch(159, &mut memory).is_err());
}

#[test]
fn wait_any_returns_the_signaled_index_and_wait_all_needs_every_object() {
    let (mut kernel, mut memory) = kernel();
    let array = SCRATCH + 0x80;
    for index in 0..3 {
        event(&mut memory, SCRATCH + index * 0x20, 1, index == 2);
        memory
            .write32(array + index * 4, SCRATCH + index * 0x20)
            .unwrap();
    }
    // KeWaitForMultipleObjects(Count, Objects, WaitAny = 1, ..., Timeout, Blocks).
    assert_eq!(
        returned(
            &mut kernel,
            &mut memory,
            158,
            &[3, array, 1, 0, 0, 0, ZERO, 0]
        ),
        2
    );
    assert_eq!(memory.read32(SCRATCH + 0x44), Ok(0));
    event(&mut memory, SCRATCH, 1, true);
    assert_eq!(
        returned(
            &mut kernel,
            &mut memory,
            158,
            &[2, array, 0, 0, 0, 0, ZERO, 0]
        ),
        STATUS_TIMEOUT
    );
    // The failed WaitAll took nothing.
    assert_eq!(memory.read32(SCRATCH + 4), Ok(1));
    event(&mut memory, SCRATCH + 0x20, 1, true);
    assert_eq!(
        returned(
            &mut kernel,
            &mut memory,
            158,
            &[2, array, 0, 0, 0, 0, ZERO, 0]
        ),
        0
    );
    assert_eq!(memory.read32(SCRATCH + 4), Ok(0));
    assert_eq!(memory.read32(SCRATCH + 0x24), Ok(0));
}

#[test]
fn a_blocked_wait_times_out_and_a_delay_ends_in_virtual_time() {
    let (mut kernel, mut memory) = kernel();
    event(&mut memory, SCRATCH, 0, false);
    // The only thread blocks: nothing is left to run.
    assert_eq!(
        call(
            &mut kernel,
            &mut memory,
            159,
            &[SCRATCH, 0, 0, 0, RELATIVE_1000]
        ),
        KernelOutcome::Idle
    );
    assert_eq!(kernel.next_timer_deadline(), Some(1000));
    kernel
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 999,
                system_100ns: 999,
            },
        )
        .unwrap();
    assert_eq!(kernel.schedule(&mut memory), Ok(KernelOutcome::Idle));
    kernel
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 1000,
                system_100ns: 1000,
            },
        )
        .unwrap();
    assert_eq!(kernel.schedule(&mut memory), Ok(KernelOutcome::Continue));
    assert_eq!(kernel.cpu.regs[EAX], STATUS_TIMEOUT);
    assert_eq!(kernel.cpu.eip, 0x10400);
    // KeDelayExecutionThread(Mode, Alertable, Interval) ends with success.
    assert_eq!(
        call(&mut kernel, &mut memory, 99, &[0, 0, RELATIVE_1000]),
        KernelOutcome::Idle
    );
    assert_eq!(kernel.next_timer_deadline(), Some(2000));
    kernel
        .advance_time(
            &mut memory,
            Clocks {
                interrupt_100ns: 2000,
                system_100ns: 2000,
            },
        )
        .unwrap();
    assert_eq!(kernel.schedule(&mut memory), Ok(KernelOutcome::Continue));
    assert_eq!(kernel.cpu.regs[EAX], 0);
}

#[test]
fn a_service_routine_sets_the_event_a_thread_waits_on() {
    let (mut kernel, mut memory) = kernel();
    let interrupt = SCRATCH + 0x100;
    let wake = SCRATCH;
    event(&mut memory, wake, 1, false);
    // KeInitializeInterrupt(Interrupt, Routine, Context, Vector 0x33, Irql
    // 24, LevelSensitive, not shared); KeConnectInterrupt.
    returned(
        &mut kernel,
        &mut memory,
        109,
        &[interrupt, 0x15000, 0x1234, 0x33, 24, 0, 0],
    );
    assert_eq!(returned(&mut kernel, &mut memory, 98, &[interrupt]), 1);
    assert_eq!(
        call(&mut kernel, &mut memory, 159, &[wake, 0, 0, 0, 0]),
        KernelOutcome::Idle
    );
    // The routine runs stdcall (Interrupt, Context) at its IRQL.
    assert_eq!(kernel.deliver_interrupt(&mut memory, 3), Ok(true));
    assert!(kernel.in_interrupt());
    assert_eq!(kernel.cpu.eip, 0x15000);
    let sp = kernel.cpu.regs[ESP];
    assert_eq!(memory.read32(sp), Ok(INTERRUPT_RETURN));
    assert_eq!(memory.read32(sp + 4), Ok(interrupt));
    assert_eq!(memory.read32(sp + 8), Ok(0x1234));
    assert_eq!(memory.read8(xbox::kernel::KPCR_ADDRESS + 0x24), Ok(24));
    assert_eq!(memory.read32(interrupt + 0x14), Ok(1));
    // A blocking wait cannot run in a service routine; KeSetEvent can.
    let frame = sp - 24;
    for (index, value) in [0x10400, wake, 0, 0, 0, 0].into_iter().enumerate() {
        memory.write32(frame + index as u32 * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = frame;
    assert!(kernel.dispatch(159, &mut memory).is_err());
    kernel.cpu.regs[ESP] = sp;
    assert_eq!(returned(&mut kernel, &mut memory, 145, &[wake, 1, 0]), 0);
    // `ret 8` back to the sentinel resumes what the routine interrupted.
    kernel.cpu.regs[ESP] = sp + 12;
    kernel.cpu.eip = INTERRUPT_RETURN;
    assert_eq!(
        kernel.dispatch_return(&mut memory),
        Ok(KernelOutcome::Continue)
    );
    assert!(!kernel.in_interrupt());
    assert_eq!(kernel.schedule(&mut memory), Ok(KernelOutcome::Continue));
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(wake + 4), Ok(0));
}

#[test]
fn events_behind_handles_are_created_set_and_waited_on() {
    let (mut kernel, mut memory) = kernel();
    let handle_out = SCRATCH;
    // NtCreateEvent(Handle, no attributes, SynchronizationEvent, not set).
    assert_eq!(
        returned(&mut kernel, &mut memory, 189, &[handle_out, 0, 1, 0]),
        0
    );
    let handle = memory.read32(handle_out).unwrap();
    // NtWaitForSingleObject(Handle, Alertable, Timeout).
    assert_eq!(
        returned(&mut kernel, &mut memory, 233, &[handle, 0, ZERO]),
        STATUS_TIMEOUT
    );
    // NtSetEvent(Handle, PreviousState).
    assert_eq!(
        returned(&mut kernel, &mut memory, 225, &[handle, SCRATCH + 4]),
        0
    );
    assert_eq!(memory.read32(SCRATCH + 4), Ok(0));
    // NtWaitForSingleObjectEx(Handle, Mode, Alertable, Timeout).
    assert_eq!(
        returned(&mut kernel, &mut memory, 234, &[handle, 0, 0, ZERO]),
        0
    );
    assert_eq!(
        returned(&mut kernel, &mut memory, 234, &[handle, 0, 0, ZERO]),
        STATUS_TIMEOUT
    );
    // An unknown event type is a parameter error; NtClose ends the handle.
    assert_eq!(
        returned(&mut kernel, &mut memory, 189, &[handle_out, 0, 2, 0]),
        0xc000_000d
    );
    assert_eq!(returned(&mut kernel, &mut memory, 187, &[handle]), 0);
    assert_eq!(
        returned(&mut kernel, &mut memory, 225, &[handle, 0]),
        0xc000_0008
    );
}

#[test]
fn object_references_by_handle_check_the_type_and_return_the_object() {
    let (mut kernel, mut memory) = kernel();
    let (event_type, thread_type) = (SCRATCH + 0x100, SCRATCH + 0x120);
    kernel.register_object_type(event_type, ObjectKind::Event);
    kernel.register_object_type(thread_type, ObjectKind::Thread);
    // NtCreateEvent, then ObReferenceObjectByHandle(Handle, type, &Object).
    returned(&mut kernel, &mut memory, 189, &[SCRATCH, 0, 1, 0]);
    let handle = memory.read32(SCRATCH).unwrap();
    let object = SCRATCH + 8;
    assert_eq!(
        returned(&mut kernel, &mut memory, 246, &[handle, event_type, object]),
        0
    );
    let address = memory.read32(object).unwrap();
    // The object is the event itself: setting it by handle signals it there.
    returned(&mut kernel, &mut memory, 225, &[handle, 0]);
    assert_eq!(memory.read32(address + 4), Ok(1));
    // No type given: no check. The wrong type: a mismatch, and nothing written.
    memory.write32(object, 0).unwrap();
    assert_eq!(
        returned(&mut kernel, &mut memory, 246, &[handle, 0, object]),
        0
    );
    assert_eq!(memory.read32(object), Ok(address));
    memory.write32(object, 0).unwrap();
    assert_eq!(
        returned(
            &mut kernel,
            &mut memory,
            246,
            &[handle, thread_type, object]
        ),
        0xc000_0024
    );
    assert_eq!(memory.read32(object), Ok(0));
    // A handle that is not open.
    assert_eq!(
        returned(&mut kernel, &mut memory, 246, &[0x1234, event_type, object]),
        0xc000_0008
    );
    // NtCurrentThread() names the running thread, and only as a thread.
    assert_eq!(
        returned(
            &mut kernel,
            &mut memory,
            246,
            &[0xffff_fffe, thread_type, object]
        ),
        0
    );
    assert_eq!(
        memory.read32(object),
        Ok(kernel
            .thread_info(kernel.current_thread_id().unwrap())
            .unwrap()
            .object)
    );
    assert_eq!(
        returned(
            &mut kernel,
            &mut memory,
            246,
            &[0xffff_fffe, event_type, object]
        ),
        0xc000_0024
    );
}

#[test]
fn references_taken_on_objects_are_dropped_one_for_one() {
    let (mut kernel, mut memory) = kernel();
    returned(&mut kernel, &mut memory, 189, &[SCRATCH, 0, 1, 0]);
    let handle = memory.read32(SCRATCH).unwrap();
    returned(&mut kernel, &mut memory, 246, &[handle, 0, SCRATCH + 8]);
    let object = memory.read32(SCRATCH + 8).unwrap();
    // ObfReferenceObject (251) / ObfDereferenceObject (250) take the object in ECX.
    let fast = |kernel: &mut Kernel, memory: &mut Memory, ordinal: u32, object: u32| {
        kernel.cpu.regs[ECX] = object;
        call(kernel, memory, ordinal, &[])
    };
    assert_eq!(
        fast(&mut kernel, &mut memory, 251, object),
        KernelOutcome::Continue
    );
    assert_eq!(
        fast(&mut kernel, &mut memory, 250, object),
        KernelOutcome::Continue
    );
    assert_eq!(
        fast(&mut kernel, &mut memory, 250, object),
        KernelOutcome::Continue
    );
    // The reference of the handle itself is not the title's to drop.
    kernel.cpu.regs[ECX] = object;
    let sp = kernel.cpu.regs[ESP] - 4;
    memory.write32(sp, 0x10400).unwrap();
    kernel.cpu.regs[ESP] = sp;
    assert!(kernel.dispatch(250, &mut memory).is_err());
    // An address that is no object.
    kernel.cpu.regs[ECX] = 0x4321;
    let sp = kernel.cpu.regs[ESP] - 4;
    memory.write32(sp, 0x10400).unwrap();
    kernel.cpu.regs[ESP] = sp;
    assert!(kernel.dispatch(251, &mut memory).is_err());
}
