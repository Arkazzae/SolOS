use xbox::cpu::{Cpu, EAX, EBX, ESP};
use xbox::kernel::{
    BOOTSTRAP_RETURN, FX_SAVE_SIZE, KPCR_ADDRESS, Kernel, KernelError, KernelOutcome,
    THREAD_RETURN, ThreadState,
};
use xbox::memory::Memory;
use xbox::sync;

const STACK_TOP: u32 = 0x0400_0000;
const STACK_LIMIT: u32 = STACK_TOP - 0x10000;
const CODE: u32 = 0x10000;
const OUTPUT: u32 = 0x12000;
const HANDLE: u32 = OUTPUT;
const ID: u32 = OUTPUT + 4;

fn setup() -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(CODE, 0x4000).unwrap();
    memory
        .map_zeroed(STACK_LIMIT, STACK_TOP - STACK_LIMIT)
        .unwrap();
    memory.write_bytes(CODE, &[0xc3]).unwrap();
    // void StartRoutine(void *context): store context, then stdcall return.
    memory
        .write_bytes(
            CODE + 0x100,
            &[
                0x8b, 0x44, 0x24, 0x04, // mov eax,[esp+4]
                0xa3, 0x10, 0x20, 0x01, 0x00, // mov [OUTPUT+0x10],eax
                0xc2, 0x04, 0x00,
            ],
        )
        .unwrap();
    // SystemRoutine(start,context): invoke the supplied guest start function.
    memory
        .write_bytes(
            CODE + 0x200,
            &[
                0xff, 0x74, 0x24, 0x08, // push [esp+8] (context)
                0xff, 0x54, 0x24, 0x08, // call [esp+8] (start after the push)
                0xc2, 0x08, 0x00,
            ],
        )
        .unwrap();
    let cpu = Cpu::new(CODE, STACK_TOP - 16);
    let kernel = Kernel::new(&mut memory, cpu, STACK_TOP, STACK_LIMIT).unwrap();
    (kernel, memory)
}

fn frame(kernel: &mut Kernel, memory: &mut Memory, ordinal: u32, arguments: &[u32]) -> u32 {
    let before = kernel.cpu.regs[ESP];
    let at = before - (arguments.len() as u32 + 1) * 4;
    memory.write32(at, CODE + 0x400).unwrap();
    for (n, &value) in arguments.iter().enumerate() {
        memory.write32(at + (n as u32 + 1) * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = at;
    kernel.cpu.eip = 0x8000_0000 | ordinal;
    before
}

fn create(
    kernel: &mut Kernel,
    memory: &mut Memory,
    suspended: bool,
    system: u32,
    context: u32,
) -> u32 {
    let before = frame(
        kernel,
        memory,
        255,
        &[
            HANDLE,
            0,
            0x10000,
            180,
            ID,
            CODE + 0x100,
            context,
            u32::from(suspended),
            0,
            system,
        ],
    );
    assert_eq!(
        kernel.dispatch(255, memory).unwrap(),
        KernelOutcome::Continue
    );
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.cpu.regs[ESP], before); // All ten arguments cleaned.
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    memory.read32(ID).unwrap()
}

fn execute_to_return(kernel: &mut Kernel, memory: &mut Memory) {
    for _ in 0..32 {
        if kernel.cpu.eip == THREAD_RETURN {
            return;
        }
        kernel.cpu.step(memory).unwrap();
    }
    panic!("child did not return: {:#x}", kernel.cpu.eip);
}

#[test]
fn bootstrap_has_a_real_kpcr_stack_bounds_and_explicit_return() {
    let (mut kernel, mut memory) = setup();
    assert_eq!(kernel.cpu.fs_base, KPCR_ADDRESS);
    assert_eq!(memory.read32(KPCR_ADDRESS).unwrap(), u32::MAX);
    assert_eq!(
        memory.read32(KPCR_ADDRESS + 4).unwrap(),
        STACK_TOP - FX_SAVE_SIZE
    );
    assert_eq!(memory.read32(KPCR_ADDRESS + 8).unwrap(), STACK_LIMIT);
    assert_eq!(memory.read32(KPCR_ADDRESS + 0x18).unwrap(), KPCR_ADDRESS);
    assert_eq!(memory.read32(KPCR_ADDRESS + 0x1c).unwrap(), KPCR_ADDRESS);
    assert_eq!(
        memory.read32(KPCR_ADDRESS + 0x20).unwrap(),
        KPCR_ADDRESS + 0x28
    );
    let first = kernel.thread_info(4).unwrap();
    assert_eq!(memory.read32(KPCR_ADDRESS + 0x28).unwrap(), first.object);
    assert_eq!(memory.read32(first.object + 0x28).unwrap(), 0);
    assert_eq!(
        memory.read32(kernel.cpu.regs[ESP]).unwrap(),
        BOOTSTRAP_RETURN
    );
    kernel.cpu.step(&mut memory).unwrap(); // Actual guest RET.
    assert_eq!(kernel.cpu.eip, BOOTSTRAP_RETURN);
    assert_eq!(
        kernel.dispatch_return(&mut memory).unwrap(),
        KernelOutcome::Finished
    );
    assert_eq!(kernel.thread_info(4).unwrap().exit_status, Some(0));
}

#[test]
fn ten_argument_create_runs_system_then_start_without_losing_parent() {
    let (mut kernel, mut memory) = setup();
    kernel.cpu.regs[EBX] = 0x12345678;
    let child = create(&mut kernel, &mut memory, false, CODE + 0x200, 0xabcde);
    let parent = kernel.cpu;
    assert_eq!(kernel.current_thread_id(), Some(4));
    assert_eq!(kernel.thread_count(), 2);
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(child));
    assert_eq!(kernel.cpu.eip, CODE + 0x200);
    assert_eq!(
        memory.read32(kernel.cpu.regs[ESP] + 4).unwrap(),
        CODE + 0x100
    );
    assert_eq!(memory.read32(kernel.cpu.regs[ESP] + 8).unwrap(), 0xabcde);
    execute_to_return(&mut kernel, &mut memory);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0xabcde);
    assert_eq!(
        kernel.dispatch_return(&mut memory).unwrap(),
        KernelOutcome::Continue
    );
    assert_eq!(kernel.current_thread_id(), Some(4));
    assert_eq!(kernel.cpu, parent);
    let child_info = kernel.thread_info(child).unwrap();
    assert_eq!(child_info.state, ThreadState::Terminated);
    assert_eq!(memory.read32(child_info.object + 4).unwrap(), 1);
    assert_eq!(memory.read8(child_info.object + 0x77).unwrap(), 1);
}

#[test]
fn suspended_threads_wait_for_resume_and_report_previous_suspend_count() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, true, 0, 0x99);
    let handle = memory.read32(HANDLE).unwrap();
    for _ in 0..3 {
        kernel.schedule(&mut memory).unwrap();
        assert_eq!(kernel.current_thread_id(), Some(4));
    }
    frame(&mut kernel, &mut memory, 224, &[handle, OUTPUT + 8]);
    kernel.dispatch(224, &mut memory).unwrap();
    assert_eq!(memory.read32(OUTPUT + 8).unwrap(), 1);
    assert_eq!(kernel.thread_info(child).unwrap().suspend_count, 0);
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(child));
    assert_eq!(kernel.cpu.eip, CODE + 0x100); // NULL SystemRoutine fallback.
    execute_to_return(&mut kernel, &mut memory);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0x99);
}

#[test]
fn closing_handle_does_not_kill_child_or_cancel_it_when_parent_terminates() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, false, 0, 0x5678);
    let handle = memory.read32(HANDLE).unwrap();
    frame(&mut kernel, &mut memory, 187, &[handle]);
    kernel.dispatch(187, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.thread_info(child).unwrap().state, ThreadState::Ready);
    frame(&mut kernel, &mut memory, 187, &[handle]);
    kernel.dispatch(187, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc0000008);
    frame(&mut kernel, &mut memory, 258, &[0x123]);
    assert_eq!(
        kernel.dispatch(258, &mut memory).unwrap(),
        KernelOutcome::Continue
    );
    assert_eq!(kernel.current_thread_id(), Some(child));
    assert_eq!(kernel.thread_info(4).unwrap().exit_status, Some(0x123));
    execute_to_return(&mut kernel, &mut memory);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0x5678);
    assert_eq!(
        kernel.dispatch_return(&mut memory).unwrap(),
        KernelOutcome::Finished
    );
}

#[test]
fn tls_is_reserved_below_tib_base_but_guest_payload_and_self_pointer_are_not_initialized() {
    let (mut kernel, mut memory) = setup();
    memory.write_bytes(OUTPUT + 0x100, &[0xaa; 168]).unwrap();
    let child = create(&mut kernel, &mut memory, false, CODE + 0x200, 0);
    let info = kernel.thread_info(child).unwrap();
    let tib_base = info.stack_base - FX_SAVE_SIZE;
    assert_eq!(info.tls_data, tib_base - 180);
    assert_eq!((info.tls_data + 4) & 15, 0);
    assert_eq!(tib_base.wrapping_add((-45i32 * 4) as u32), info.tls_data);
    assert_eq!(memory.read32(info.object + 0x28).unwrap(), info.tls_data);
    let mut tls = [0xff; 180];
    memory.read_bytes(info.tls_data, &mut tls).unwrap();
    assert_eq!(tls, [0; 180]); // Zeroed allocation; no host template/self fixups.
    assert_eq!(memory.read16(tib_base).unwrap(), 0x027f);
    assert_eq!(memory.read32(tib_base + 24).unwrap(), 0x1f80);
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(memory.read32(KPCR_ADDRESS + 4).unwrap(), tib_base);
}

#[test]
fn round_robin_preserves_registers_and_each_threads_seh_chain() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, false, 0, 0);
    memory.write32(KPCR_ADDRESS, 0x12345678).unwrap();
    kernel.cpu.regs[EBX] = 0x11223344;
    let parent_pc = kernel.cpu.eip;
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(child));
    assert_eq!(memory.read32(KPCR_ADDRESS).unwrap(), u32::MAX);
    memory.write32(KPCR_ADDRESS, 0x87654321).unwrap();
    kernel.cpu.regs[EBX] = 0xaabbccdd;
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(4));
    assert_eq!(kernel.cpu.regs[EBX], 0x11223344);
    assert_eq!(kernel.cpu.eip, parent_pc);
    assert_eq!(memory.read32(KPCR_ADDRESS).unwrap(), 0x12345678);
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EBX], 0xaabbccdd);
    assert_eq!(memory.read32(KPCR_ADDRESS).unwrap(), 0x87654321);
}

#[test]
fn invalid_output_pointers_and_unknown_ordinals_have_no_success_side_effects() {
    let (mut kernel, mut memory) = setup();
    frame(
        &mut kernel,
        &mut memory,
        255,
        &[
            HANDLE,
            0,
            0x10000,
            180,
            0xdead0000,
            CODE + 0x100,
            0,
            0,
            0,
            CODE + 0x200,
        ],
    );
    let before = kernel.cpu;
    let mapped = memory.mapped_bytes();
    assert!(kernel.dispatch(255, &mut memory).is_err());
    assert_eq!(kernel.cpu, before);
    assert_eq!(kernel.thread_count(), 1);
    assert_eq!(memory.read32(HANDLE).unwrap(), 0);
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(
        kernel.dispatch(0x1234, &mut memory),
        Err(KernelError::UnsupportedOrdinal(0x1234))
    );
    assert_eq!(kernel.cpu, before);
}

#[test]
fn no_runnable_thread_is_idle_until_its_handle_is_resumed() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, true, 0, 0);
    frame(&mut kernel, &mut memory, 258, &[0]);
    assert_eq!(
        kernel.dispatch(258, &mut memory).unwrap(),
        KernelOutcome::Idle
    );
    assert_eq!(kernel.current_thread_id(), None);
    assert_eq!(kernel.live_threads(), 1);
    assert_eq!(
        kernel.thread_info(child).unwrap().state,
        ThreadState::Suspended
    );
}

#[test]
fn process_list_tracks_live_threads_and_objects_survive_handle_close() {
    let (mut kernel, mut memory) = setup();
    let parent = kernel.thread_info(4).unwrap();
    let process = memory.read32(parent.object + 0x44).unwrap();
    let head = process + 8;
    assert_eq!(memory.read32(head).unwrap(), parent.object + 0x104);
    let child = create(&mut kernel, &mut memory, false, 0, 0);
    let object = kernel.thread_info(child).unwrap().object;
    assert_eq!(memory.read32(head + 4).unwrap(), object + 0x104);
    assert_eq!(memory.read32(object + 0x104).unwrap(), head);
    assert_eq!(
        memory.read32(object + 0x108).unwrap(),
        parent.object + 0x104
    );
    kernel.schedule(&mut memory).unwrap();
    frame(&mut kernel, &mut memory, 258, &[0x77]);
    kernel.dispatch(258, &mut memory).unwrap();
    assert_eq!(memory.read32(head).unwrap(), parent.object + 0x104);
    assert_eq!(memory.read32(head + 4).unwrap(), parent.object + 0x104);
    assert_eq!(memory.read32(object + 0x120).unwrap(), 0x77);
    // A terminated object remains queryable while the caller owns a handle.
    assert_eq!(memory.read32(object + 4).unwrap(), 1);
    assert_eq!(memory.read32(process + 0x10).unwrap(), 1);
}

fn guest_step(kernel: &mut Kernel, memory: &mut Memory) -> KernelOutcome {
    let pc = kernel.cpu.eip;
    if pc == THREAD_RETURN || pc == BOOTSTRAP_RETURN {
        return kernel.dispatch_return(memory).unwrap();
    }
    if pc & 0x80000000 != 0 {
        return kernel.dispatch(pc & 0x7fffffff, memory).unwrap();
    }
    kernel.cpu.step(memory).unwrap();
    KernelOutcome::Continue
}

#[test]
fn rtl_void_calls_preserve_eax_and_ownership_uses_kthread_not_numeric_id() {
    let (mut kernel, mut memory) = setup();
    let section = OUTPUT + 0x200;
    kernel.cpu.regs[EAX] = 0xaabbccdd;
    frame(&mut kernel, &mut memory, 291, &[section]);
    kernel.dispatch(291, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xaabbccdd);
    frame(&mut kernel, &mut memory, 277, &[section]);
    kernel.dispatch(277, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xaabbccdd);
    let object = kernel.thread_info(4).unwrap().object;
    assert_eq!(
        sync::inspect(&memory, section).unwrap().owning_thread,
        object
    );
    frame(&mut kernel, &mut memory, 306, &[section]);
    kernel.dispatch(306, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 1);
    assert_eq!(sync::inspect(&memory, section).unwrap().recursion_count, 2);
    for expected in [1, 0] {
        frame(&mut kernel, &mut memory, 294, &[section]);
        kernel.dispatch(294, &mut memory).unwrap();
        assert_eq!(
            sync::inspect(&memory, section).unwrap().recursion_count,
            expected
        );
    }
}

#[test]
fn unknown_or_terminated_critical_owner_is_an_error_without_fake_success() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, false, 0, 0);
    let object = kernel.thread_info(child).unwrap().object;
    let section = OUTPUT + 0x200;
    for owner in [0xdead0000, object] {
        frame(&mut kernel, &mut memory, 291, &[section]);
        kernel.dispatch(291, &mut memory).unwrap();
        if owner == object {
            kernel.schedule(&mut memory).unwrap();
            frame(&mut kernel, &mut memory, 258, &[0]);
            kernel.dispatch(258, &mut memory).unwrap();
            assert_eq!(kernel.current_thread_id(), Some(4));
        }
        memory.write32(section + 0x10, 0).unwrap();
        memory.write32(section + 0x14, 1).unwrap();
        memory.write32(section + 0x18, owner).unwrap();
        frame(&mut kernel, &mut memory, 277, &[section]);
        let before = kernel.cpu;
        assert!(kernel.dispatch(277, &mut memory).is_err());
        assert_eq!(kernel.cpu, before);
        let state = sync::inspect(&memory, section).unwrap();
        assert_eq!(
            (state.lock_count, state.recursion_count, state.owning_thread),
            (0, 1, owner)
        );
    }
}

#[test]
fn two_guest_threads_block_and_handoff_after_the_final_recursive_leave() {
    let (mut kernel, mut memory) = setup();
    let section = OUTPUT + 0x200;
    let marker_a = OUTPUT + 0x10;
    let marker_b = OUTPUT + 0x14;
    let iat = CODE + 0x3000;
    memory.write32(iat, 0x80000000 | 277).unwrap();
    memory.write32(iat + 4, 0x80000000 | 294).unwrap();
    frame(&mut kernel, &mut memory, 291, &[section]);
    kernel.dispatch(291, &mut memory).unwrap();
    fn call(code: &mut Vec<u8>, section: u32, thunk: u32) {
        code.push(0x68);
        code.extend(section.to_le_bytes());
        code.extend([0xff, 0x15]);
        code.extend(thunk.to_le_bytes());
    }
    fn store(code: &mut Vec<u8>, address: u32) {
        code.extend([0xc7, 0x05]);
        code.extend(address.to_le_bytes());
        code.extend(1u32.to_le_bytes());
    }
    let mut a = Vec::new();
    call(&mut a, section, iat);
    call(&mut a, section, iat);
    store(&mut a, marker_a);
    call(&mut a, section, iat + 4);
    call(&mut a, section, iat + 4);
    a.extend([0xc2, 4, 0]);
    let mut b = Vec::new();
    call(&mut b, section, iat);
    store(&mut b, marker_b);
    call(&mut b, section, iat + 4);
    b.extend([0xc2, 4, 0]);
    memory.write_bytes(CODE + 0x100, &a).unwrap();
    memory.write_bytes(CODE + 0x300, &b).unwrap();
    let thread_a = create(&mut kernel, &mut memory, false, 0, 0);
    frame(
        &mut kernel,
        &mut memory,
        255,
        &[HANDLE, 0, 0x10000, 180, ID, CODE + 0x300, 0, 0, 0, 0],
    );
    kernel.dispatch(255, &mut memory).unwrap();
    let thread_b = memory.read32(ID).unwrap();
    let b_info = kernel.thread_info(thread_b).unwrap();
    frame(&mut kernel, &mut memory, 258, &[0]);
    kernel.dispatch(258, &mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(thread_a));
    for _ in 0..32 {
        if memory.read32(marker_a).unwrap() == 1 {
            break;
        }
        guest_step(&mut kernel, &mut memory);
    }
    assert_eq!(sync::inspect(&memory, section).unwrap().recursion_count, 2);
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(thread_b));
    for _ in 0..8 {
        if kernel.thread_info(thread_b).unwrap().state == ThreadState::Waiting {
            break;
        }
        guest_step(&mut kernel, &mut memory);
    }
    assert_eq!(
        kernel.thread_info(thread_b).unwrap().state,
        ThreadState::Waiting
    );
    assert_eq!(kernel.current_thread_id(), Some(thread_a));
    assert_eq!(memory.read32(marker_b).unwrap(), 0); // No premature success.
    for _ in 0..8 {
        if sync::inspect(&memory, section).unwrap().recursion_count == 1 {
            break;
        }
        guest_step(&mut kernel, &mut memory);
    }
    assert_eq!(
        kernel.thread_info(thread_b).unwrap().state,
        ThreadState::Waiting
    );
    for _ in 0..8 {
        if kernel.thread_info(thread_b).unwrap().state == ThreadState::Ready {
            break;
        }
        guest_step(&mut kernel, &mut memory);
    }
    assert_eq!(
        kernel.thread_info(thread_b).unwrap().state,
        ThreadState::Ready
    );
    assert_eq!(
        sync::inspect(&memory, section).unwrap().owning_thread,
        b_info.object
    );
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(thread_b));
    assert_eq!(kernel.cpu.regs[ESP], b_info.tls_data - 8); // Blocked ret4 completed once.
    let mut result = KernelOutcome::Continue;
    for _ in 0..64 {
        result = guest_step(&mut kernel, &mut memory);
        if result == KernelOutcome::Finished {
            break;
        }
    }
    assert_eq!(result, KernelOutcome::Finished);
    assert_eq!(memory.read32(marker_b).unwrap(), 1);
    assert_eq!(sync::inspect(&memory, section).unwrap().lock_count, -1);
}

#[test]
fn reservations_are_zeroed_page_rounded_and_share_the_thread_cursor() {
    let (mut kernel, mut memory) = setup();
    let first = kernel.reserve(&mut memory, 1).unwrap();
    let second = kernel.reserve(&mut memory, 4097).unwrap();
    assert_eq!((first, second), (0x8100_1000, 0x8100_2000));
    assert_eq!(memory.read32(second + 8192 - 4).unwrap(), 0);
    memory.write32(first, 0x1234_5678).unwrap();
    assert_eq!(
        memory
            .read_physical32(Memory::physical_alias(first))
            .unwrap(),
        0x1234_5678
    );
    assert!(memory.read32(Memory::physical_alias(first)).is_err());
    let child = create(&mut kernel, &mut memory, false, 0, 0);
    assert_eq!(kernel.thread_info(child).unwrap().object, 0x8100_4000);
    assert_eq!(memory.read32(first).unwrap(), 0x1234_5678);
}

#[test]
fn failed_reservation_has_no_partial_mapping_and_does_not_consume_cursor() {
    let (mut kernel, mut memory) = setup();
    let mapped = memory.mapped_bytes();
    assert!(matches!(
        kernel.reserve(&mut memory, 0),
        Err(KernelError::Invalid(_))
    ));
    assert!(matches!(
        kernel.reserve(&mut memory, u32::MAX),
        Err(KernelError::Invalid(_))
    ));
    assert_eq!(
        kernel.reserve(&mut memory, 0x0280_0000),
        Err(KernelError::InsufficientResources)
    );
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(kernel.reserve(&mut memory, 1).unwrap(), 0x8100_1000);

    // A later page aliases pre-existing low RAM. Preflight must detect it
    // before mapping the first page or erasing any guest bytes.
    memory.map_zeroed(0x0100_3000, 4096).unwrap();
    memory.write32(0x0100_3000, 0xdead_beef).unwrap();
    let mapped = memory.mapped_bytes();
    assert_eq!(
        kernel.reserve(&mut memory, 8192),
        Err(KernelError::AddressConflict(0x8100_3000))
    );
    assert_eq!(memory.mapped_bytes(), mapped);
    assert!(memory.read8(0x8100_2000).is_err());
    assert_eq!(memory.read32(0x0100_3000).unwrap(), 0xdead_beef);
    assert_eq!(kernel.reserve(&mut memory, 4096).unwrap(), 0x8100_2000);
}

#[test]
fn ram_budget_exhaustion_is_an_explicit_resource_error() {
    let (mut kernel, mut memory) = setup();
    let remaining = xbox::memory::MAX_MAPPED_BYTES - memory.mapped_bytes();
    memory.map_zeroed(0x9000_0000, remaining as u32).unwrap();
    assert_eq!(
        kernel.reserve(&mut memory, 4096),
        Err(KernelError::InsufficientResources)
    );
    assert_eq!(memory.mapped_bytes(), xbox::memory::MAX_MAPPED_BYTES);
    assert!(memory.read8(0x8100_1000).is_err());
}

#[test]
fn guest_hal_registration_ret8_preserves_eax_and_does_not_execute_the_callback() {
    let (mut kernel, mut memory) = setup();
    let registration = OUTPUT + 0x400;
    let after_marker = OUTPUT + 0x20;
    let iat = CODE + 0x3000;
    memory.write32(registration, CODE + 0x100).unwrap();
    memory.write32(registration + 4, (-7i32) as u32).unwrap();
    memory.write32(iat, 0x8000_0000 | 47).unwrap();
    let mut code = vec![0xb8]; // mov eax,sentinel
    code.extend(0x1234_5678u32.to_le_bytes());
    code.extend([0x6a, 1, 0x68]); // push TRUE; push registration
    code.extend(registration.to_le_bytes());
    code.extend([0xff, 0x15]); // call [iat]
    code.extend(iat.to_le_bytes());
    let after_call = CODE + 0x500 + code.len() as u32;
    code.push(0xa3); // mov [after_marker],eax
    code.extend(after_marker.to_le_bytes());
    code.push(0xc3);
    memory.write_bytes(CODE + 0x500, &code).unwrap();
    kernel.cpu.eip = CODE + 0x500;
    let stack = kernel.cpu.regs[ESP];
    for _ in 0..8 {
        if kernel.cpu.eip == after_call {
            break;
        }
        guest_step(&mut kernel, &mut memory);
    }
    assert_eq!(kernel.cpu.eip, after_call);
    assert_eq!(kernel.cpu.regs[ESP], stack); // stdcall ret8 consumed exactly once.
    assert_eq!(kernel.cpu.regs[EAX], 0x1234_5678);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0); // Callback is guest code, never inlined.
    let pending = kernel.shutdown_notifications(&memory).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        (
            pending[0].registration,
            pending[0].routine,
            pending[0].priority
        ),
        (registration, CODE + 0x100, -7)
    );
    guest_step(&mut kernel, &mut memory);
    assert_eq!(memory.read32(after_marker).unwrap(), 0x1234_5678);
}

#[test]
fn shutdown_registrations_belong_to_kernel_and_unregistration_respects_boolean_abi() {
    let (mut kernel, mut memory) = setup();
    let first = OUTPUT + 0x400;
    let second = OUTPUT + 0x420;
    for (address, priority) in [(first, 1u32), (second, 20)] {
        memory.write32(address, CODE + 0x100).unwrap();
        memory.write32(address + 4, priority).unwrap();
    }
    let mapped = memory.mapped_bytes();
    frame(&mut kernel, &mut memory, 47, &[first, 0x100]);
    kernel.dispatch(47, &mut memory).unwrap(); // BOOLEAN low byte zero -> unregister.
    assert_eq!(memory.mapped_bytes(), mapped);
    assert!(kernel.shutdown_notifications(&memory).unwrap().is_empty());
    frame(&mut kernel, &mut memory, 47, &[first, 1]);
    kernel.dispatch(47, &mut memory).unwrap();
    assert_eq!(memory.mapped_bytes(), mapped + 4096); // Head from shared reserve arena.
    let child = create(&mut kernel, &mut memory, false, 0, 0);
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(child));
    frame(&mut kernel, &mut memory, 47, &[second, 0xffff_ff01]);
    kernel.dispatch(47, &mut memory).unwrap();
    frame(&mut kernel, &mut memory, 258, &[0]);
    kernel.dispatch(258, &mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(4));
    assert_eq!(
        kernel
            .shutdown_notifications(&memory)
            .unwrap()
            .iter()
            .map(|entry| entry.registration)
            .collect::<Vec<_>>(),
        [second, first]
    );
    frame(&mut kernel, &mut memory, 47, &[second, 0]);
    kernel.dispatch(47, &mut memory).unwrap();
    assert_eq!(
        kernel
            .shutdown_notifications(&memory)
            .unwrap()
            .iter()
            .map(|entry| entry.registration)
            .collect::<Vec<_>>(),
        [first]
    );
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0);
}

#[test]
fn bad_or_duplicate_shutdown_registration_has_no_fake_return_or_callback_effects() {
    let (mut kernel, mut memory) = setup();
    for address in [0, 0xdead_0000, OUTPUT + 1] {
        frame(&mut kernel, &mut memory, 47, &[address, 1]);
        let cpu = kernel.cpu;
        let mapped = memory.mapped_bytes();
        assert!(kernel.dispatch(47, &mut memory).is_err());
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(memory.mapped_bytes(), mapped);
        assert!(kernel.shutdown_notifications(&memory).unwrap().is_empty());
    }
    let registration = OUTPUT + 0x400;
    memory.write32(registration, CODE + 0x100).unwrap();
    frame(&mut kernel, &mut memory, 47, &[registration, 1]);
    kernel.dispatch(47, &mut memory).unwrap();
    frame(&mut kernel, &mut memory, 47, &[registration, 1]);
    let cpu = kernel.cpu;
    let mapped = memory.mapped_bytes();
    assert!(matches!(
        kernel.dispatch(47, &mut memory),
        Err(KernelError::Notification(_))
    ));
    assert_eq!(kernel.cpu, cpu);
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(kernel.shutdown_notifications(&memory).unwrap().len(), 1);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0);
}

#[test]
fn dispatcher_initializers_preserve_void_eax_and_clean_the_actual_argument_count() {
    let (mut kernel, mut memory) = setup();
    let dpc = OUTPUT + 0x500;
    let timer = OUTPUT + 0x520;
    memory.write_bytes(dpc, &[0xa5; 28]).unwrap();
    memory.write_bytes(timer, &[0xa5; 40]).unwrap();
    kernel.cpu.regs[EAX] = 0xdead_beef;
    let before = frame(&mut kernel, &mut memory, 107, &[dpc, CODE + 0x100, 0x1234]);
    assert_eq!(
        kernel.dispatch(107, &mut memory).unwrap(),
        KernelOutcome::Continue
    );
    assert_eq!(kernel.cpu.regs[ESP], before); // ret12.
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0xdead_beef);
    assert_eq!(memory.read16(dpc).unwrap(), 0x13);
    assert_eq!(memory.read8(dpc + 2).unwrap(), 0);
    assert_eq!(memory.read32(dpc + 12).unwrap(), CODE + 0x100);
    assert_eq!(memory.read32(dpc + 16).unwrap(), 0x1234);
    let before = frame(&mut kernel, &mut memory, 113, &[timer, 1]);
    kernel.dispatch(113, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before); // ret8, not the DPC's ret12.
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0xdead_beef);
    assert_eq!(memory.read8(timer).unwrap(), 9); // SynchronizationTimer.
    assert_eq!(memory.read32(timer + 4).unwrap(), 0);
    assert_eq!(memory.read32(timer + 8).unwrap(), timer + 8);
    assert_eq!(memory.read32(timer + 12).unwrap(), timer + 8);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0); // No guest routine ran.
    assert_eq!(kernel.thread_count(), 1);
}

#[test]
fn dispatcher_invalid_pointer_type_or_partial_mapping_has_no_fake_void_return() {
    let (mut kernel, mut memory) = setup();
    let partial = CODE + 0x3ff0;
    memory.write_bytes(partial, &[0xa5; 16]).unwrap();
    for (ordinal, arguments) in [
        (107, vec![0, CODE + 0x100, 0]),
        (107, vec![partial, CODE + 0x100, 0]),
        (113, vec![partial, 0]),
        (113, vec![OUTPUT + 0x500, 2]),
    ] {
        frame(&mut kernel, &mut memory, ordinal, &arguments);
        let cpu = kernel.cpu;
        let mapped = memory.mapped_bytes();
        assert!(matches!(
            kernel.dispatch(ordinal, &mut memory),
            Err(KernelError::Dispatcher(_))
        ));
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(memory.mapped_bytes(), mapped);
        let mut bytes = [0; 16];
        memory.read_bytes(partial, &mut bytes).unwrap();
        assert_eq!(bytes, [0xa5; 16]);
    }
}

#[test]
fn nonvolatile_query_uses_five_arguments_returns_ntstatus_and_ret20() {
    let (mut kernel, mut memory) = setup();
    let kind = OUTPUT + 0x400;
    let length = OUTPUT + 0x404;
    let value = OUTPUT + 0x408;
    kernel.settings_profile.misc_flags = xbox::settings::XC_MISC_FLAG_DISABLE_DST;
    let before = frame(&mut kernel, &mut memory, 24, &[17, kind, value, 4, length]);
    kernel.dispatch(24, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(kind).unwrap(), 4);
    assert_eq!(memory.read32(length).unwrap(), 4);
    assert_eq!(memory.read32(value).unwrap(), 2);
    let before = frame(&mut kernel, &mut memory, 24, &[17, 0, 0, 0, length]);
    kernel.dispatch(24, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0023);
    frame(
        &mut kernel,
        &mut memory,
        24,
        &[0xffff, kind, value, 4, length],
    );
    let before = kernel.cpu;
    assert!(matches!(
        kernel.dispatch(24, &mut memory),
        Err(KernelError::Settings(_))
    ));
    assert_eq!(kernel.cpu, before);
    assert_eq!(memory.read32(value).unwrap(), 2);
}

#[test]
fn status_conversion_ret4_returns_mapped_errors_and_never_collapses_unknowns_to_zero() {
    let (mut kernel, mut memory) = setup();
    kernel.cpu.regs[EBX] = 0x1234_5678;
    for (status, dos) in [
        (0, 0),
        (0xc000_0008, 6),
        (0xc000_0023, 122),
        (0xc0ff_ffff, 317),
    ] {
        let before = frame(&mut kernel, &mut memory, 301, &[status]);
        let flags = kernel.cpu.eflags;
        kernel.dispatch(301, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[EAX], dos);
        assert_eq!(kernel.cpu.regs[ESP], before);
        assert_eq!(kernel.cpu.regs[EBX], 0x1234_5678);
        assert_eq!(kernel.cpu.eflags, flags);
        assert_eq!(kernel.cpu.eip, CODE + 0x400);
    }
}

#[test]
fn ke_cancel_timer_ret4_unlinks_once_and_handles_an_empty_queue() {
    let (mut kernel, mut memory) = setup();
    let timer = OUTPUT + 0x400;
    xbox::dispatcher::initialize_timer(&mut memory, timer, 0).unwrap();
    frame(&mut kernel, &mut memory, 97, &[timer]);
    kernel.dispatch(97, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    frame(
        &mut kernel,
        &mut memory,
        149,
        &[timer, (-20i32) as u32, u32::MAX, 0],
    );
    kernel.dispatch(149, &mut memory).unwrap();
    assert_eq!(kernel.timer_count(), 1);
    for expected in [1, 0] {
        let before = frame(&mut kernel, &mut memory, 97, &[timer]);
        kernel.dispatch(97, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[ESP], before);
        assert_eq!(kernel.cpu.regs[EAX], expected);
        assert_eq!(kernel.timer_count(), 0);
        assert_eq!(memory.read8(timer + 3).unwrap(), 0);
    }
}

#[test]
fn timer_ret16_preserves_signed_due_and_reports_old_insertion_before_explicit_time() {
    let (mut kernel, mut memory) = setup();
    let timer = OUTPUT + 0x400;
    let dpc = OUTPUT + 0x440;
    xbox::dispatcher::initialize_timer(&mut memory, timer, 0).unwrap();
    xbox::dispatcher::initialize_dpc(&mut memory, dpc, CODE + 0x100, 0x1234).unwrap();
    let initial = xbox::timers::Clocks {
        interrupt_100ns: 100,
        system_100ns: 1000,
    };
    kernel.advance_time(&mut memory, initial).unwrap();
    let due = (-216_000_000_000i64) as u64;
    let before = frame(
        &mut kernel,
        &mut memory,
        149,
        &[timer, due as u32, (due >> 32) as u32, dpc],
    );
    kernel.dispatch(149, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.timer_count(), 1);
    frame(
        &mut kernel,
        &mut memory,
        149,
        &[timer, (-20i32) as u32, u32::MAX, dpc],
    );
    kernel.dispatch(149, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 1);
    assert_eq!(memory.read32(timer + 16).unwrap(), 120);
    let cpu = kernel.cpu;
    kernel
        .advance_time(
            &mut memory,
            xbox::timers::Clocks {
                interrupt_100ns: 119,
                system_100ns: 1019,
            },
        )
        .unwrap();
    assert!(!kernel.has_pending_dpcs());
    kernel
        .advance_time(
            &mut memory,
            xbox::timers::Clocks {
                interrupt_100ns: 120,
                system_100ns: 1020,
            },
        )
        .unwrap();
    assert!(kernel.has_pending_dpcs());
    assert_eq!(kernel.cpu, cpu);
    assert_eq!(memory.read32(OUTPUT + 0x10).unwrap(), 0);
    let call = kernel.pending_dpcs(&memory).unwrap()[0];
    assert_eq!((call.dpc, call.argument1, call.argument2), (dpc, 1020, 0));
    assert_eq!(kernel.take_dpc(&mut memory).unwrap(), Some(call));
    assert!(!kernel.has_pending_dpcs());
}

#[test]
fn readonly_guest_outputs_are_rejected_before_lazy_lists_or_child_thread_mutation() {
    let (mut kernel, mut memory) = setup();
    let timer = OUTPUT + 0x400;
    xbox::dispatcher::initialize_timer(&mut memory, timer, 0).unwrap();
    memory
        .protect_user_pages(OUTPUT, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    for (ordinal, args) in [
        (149, vec![timer, (-10i32) as u32, u32::MAX, 0]),
        (47, vec![OUTPUT + 0x440, 1]),
        (
            255,
            vec![HANDLE, 0, 0x10000, 180, ID, CODE + 0x100, 0, 0, 0, 0],
        ),
    ] {
        frame(&mut kernel, &mut memory, ordinal, &args);
        let cpu = kernel.cpu;
        let mapped = memory.mapped_bytes();
        assert!(kernel.dispatch(ordinal, &mut memory).is_err());
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(memory.mapped_bytes(), mapped);
        assert_eq!(kernel.thread_count(), 1);
        assert_eq!(kernel.timer_count(), 0);
        assert!(kernel.shutdown_notifications(&memory).unwrap().is_empty());
    }
}

#[test]
fn readonly_resume_output_does_not_resume_a_suspended_child() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, true, 0, 0);
    let handle = memory.read32(HANDLE).unwrap();
    memory
        .protect_user_pages(OUTPUT, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    frame(&mut kernel, &mut memory, 224, &[handle, OUTPUT + 8]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(224, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    let thread = kernel.thread_info(child).unwrap();
    assert_eq!(
        (thread.state, thread.suspend_count),
        (ThreadState::Suspended, 1)
    );
}

#[test]
fn virtual_memory_ret20_reserves_then_commits_real_zeroed_pages() {
    let (mut kernel, mut memory) = setup();
    let base = OUTPUT + 0x400;
    let size = OUTPUT + 0x404;
    memory.write32(size, 4097).unwrap();
    let mapped = memory.mapped_bytes();
    let before = frame(&mut kernel, &mut memory, 184, &[base, 0, size, 0x2000, 4]);
    kernel.dispatch(184, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(base).unwrap(), 0x20000);
    assert_eq!(memory.read32(size).unwrap(), 8192);
    assert_eq!(memory.mapped_bytes(), mapped);
    assert!(memory.read32(0x20000).is_err());
    memory.write32(size, 4096).unwrap();
    frame(&mut kernel, &mut memory, 184, &[base, 0, size, 0x1000, 4]);
    kernel.dispatch(184, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(0x20000).unwrap(), 0);
    memory.write32(0x20000, 0xdead_beef).unwrap();
    assert_eq!(memory.read32(0x20000).unwrap(), 0xdead_beef);
}

#[test]
fn virtual_memory_rejects_readonly_outputs_aliases_and_revoked_output_access_atomically() {
    let (mut kernel, mut memory) = setup();
    let base = OUTPUT + 0x400;
    let size = OUTPUT + 0x404;
    memory.write32(size, 4096).unwrap();
    memory
        .protect_user_pages(OUTPUT, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    frame(&mut kernel, &mut memory, 184, &[base, 0, size, 0x2000, 4]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(184, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    memory
        .protect_user_pages(OUTPUT, 4096, xbox::memory::UserProtection::ReadWrite)
        .unwrap();
    let alias = 0x8000_0000 | memory.physical_address(base).unwrap();
    frame(&mut kernel, &mut memory, 184, &[base, 0, alias, 0x2000, 4]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(184, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    frame(&mut kernel, &mut memory, 184, &[base, 0, size, 0x3000, 4]);
    kernel.dispatch(184, &mut memory).unwrap();
    assert_eq!(memory.read32(base).unwrap(), 0x20000); // Earlier failures did not reserve a range.
    let inside_base = 0x20000;
    let inside_size = 0x20004;
    memory.write32(inside_base, 0x20000).unwrap();
    memory.write32(inside_size, 4096).unwrap();
    frame(
        &mut kernel,
        &mut memory,
        184,
        &[inside_base, 0, inside_size, 0x1000, 2],
    );
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(184, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    memory.check_write(inside_base, 8).unwrap(); // No RO protection was published.
    assert_eq!(memory.read32(inside_base).unwrap(), 0x20000);
    assert_eq!(memory.read32(inside_size).unwrap(), 4096);
}

#[test]
fn virtual_memory_known_invalid_inputs_return_real_status_without_successful_outputs() {
    let (mut kernel, mut memory) = setup();
    let base = OUTPUT + 0x400;
    let size = OUTPUT + 0x404;
    for (requested_size, protection, expected) in [(0, 4, 0xc000_000d), (4096, 0x999, 0xc000_0045)]
    {
        memory.write32(base, 0).unwrap();
        memory.write32(size, requested_size).unwrap();
        let before = frame(
            &mut kernel,
            &mut memory,
            184,
            &[base, 0, size, 0x2000, protection],
        );
        kernel.dispatch(184, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[EAX], expected);
        assert_eq!(kernel.cpu.regs[ESP], before);
        assert_eq!(memory.read32(base).unwrap(), 0);
        assert_eq!(memory.read32(size).unwrap(), requested_size);
    }
    frame(
        &mut kernel,
        &mut memory,
        184,
        &[base, 0, size, 0x8000_0000, 4],
    );
    let cpu = kernel.cpu;
    assert!(matches!(
        kernel.dispatch(184, &mut memory),
        Err(KernelError::VirtualMemory(_))
    ));
    assert_eq!(kernel.cpu, cpu);
}

const FILE_HANDLE: u32 = OUTPUT + 0x600;
const FILE_STATUS: u32 = OUTPUT + 0x610;
const FILE_ATTRIBUTES: u32 = OUTPUT + 0x630;
const FILE_NAME: u32 = OUTPUT + 0x640;
const FILE_NAME_BUFFER: u32 = OUTPUT + 0x680;
const VOLUME: u32 = OUTPUT + 0x800;

fn counted_name(memory: &mut Memory, header: u32, buffer: u32, name: &[u8]) {
    memory.write16(header, name.len() as u16).unwrap();
    memory.write16(header + 2, name.len() as u16).unwrap();
    memory.write32(header + 4, buffer).unwrap();
    memory.write_bytes(buffer, name).unwrap();
}

fn file_attributes(memory: &mut Memory, root: u32, path: &[u8]) {
    counted_name(memory, FILE_NAME, FILE_NAME_BUFFER, path);
    memory.write32(FILE_ATTRIBUTES, root).unwrap();
    memory.write32(FILE_ATTRIBUTES + 4, FILE_NAME).unwrap();
    memory
        .write32(FILE_ATTRIBUTES + 8, xbox::object::OBJ_CASE_INSENSITIVE)
        .unwrap();
}

fn open_directory(kernel: &mut Kernel, memory: &mut Memory) -> u32 {
    let before = frame(
        kernel,
        memory,
        202,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            3,
            0x800021,
        ],
    );
    kernel.dispatch(202, memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0);
    assert_eq!(
        memory.read32(FILE_STATUS + 4).unwrap(),
        xbox::vfs::FILE_OPENED
    );
    memory.read32(FILE_HANDLE).unwrap()
}

#[test]
fn typed_thread_and_file_handles_share_one_allocator_and_close_distinct_lifetimes() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, true, 0, 0);
    let thread_handle = memory.read32(HANDLE).unwrap();
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1\\");
    let file = open_directory(&mut kernel, &mut memory);
    assert_eq!((thread_handle, file), (0x100, 0x104));
    assert_eq!(kernel.filesystem().open_count(), 1);
    frame(&mut kernel, &mut memory, 224, &[file, 0]);
    kernel.dispatch(224, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0024);
    assert_eq!(
        kernel.thread_info(child).unwrap().state,
        ThreadState::Suspended
    );
    frame(
        &mut kernel,
        &mut memory,
        218,
        &[thread_handle, FILE_STATUS, VOLUME, 24, 3],
    );
    kernel.dispatch(218, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0024);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xc000_0024);
    frame(&mut kernel, &mut memory, 187, &[thread_handle]);
    kernel.dispatch(187, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.filesystem().open_count(), 1);
    assert_eq!(kernel.live_threads(), 2);
    frame(&mut kernel, &mut memory, 187, &[file]);
    kernel.dispatch(187, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.filesystem().open_count(), 0);
    frame(&mut kernel, &mut memory, 187, &[file]);
    kernel.dispatch(187, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0008);
    assert_eq!(
        kernel.thread_info(child).unwrap().state,
        ThreadState::Suspended
    );
}

#[test]
fn actual_open_query_close_abi_returns_explicit_cold_boot_volume_and_allocation_units() {
    let (mut kernel, mut memory) = setup();
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1");
    let file = open_directory(&mut kernel, &mut memory);
    let before = frame(
        &mut kernel,
        &mut memory,
        218,
        &[file, FILE_STATUS, VOLUME, 24, 3],
    );
    kernel.dispatch(218, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(VOLUME).unwrap(), 4096);
    assert_eq!(memory.read32(VOLUME + 4).unwrap(), 0);
    assert_eq!(memory.read32(VOLUME + 8).unwrap(), 4093); // Root, TDATA and UDATA occupy units.
    assert_eq!(memory.read32(VOLUME + 16).unwrap(), 32);
    assert_eq!(memory.read32(VOLUME + 20).unwrap(), 512);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 24);
    let before = frame(&mut kernel, &mut memory, 187, &[file]);
    kernel.dispatch(187, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.filesystem().node_count(), 3);
    assert_eq!(kernel.filesystem().open_count(), 0);
}

#[test]
fn failed_open_does_not_allocate_handle_or_file_and_successful_later_open_gets_first_id() {
    let (mut kernel, mut memory) = setup();
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1\\Missing");
    memory.write32(FILE_HANDLE, 0xaabb_ccdd).unwrap();
    frame(
        &mut kernel,
        &mut memory,
        202,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            3,
            0x800021,
        ],
    );
    kernel.dispatch(202, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0034);
    assert_eq!(memory.read32(FILE_HANDLE).unwrap(), 0xaabb_ccdd);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xc000_0034);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 0);
    assert_eq!(kernel.filesystem().open_count(), 0);
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1");
    assert_eq!(open_directory(&mut kernel, &mut memory), 0x100);
}

#[test]
fn file_outputs_readonly_or_physically_overlapping_never_publish_partial_state() {
    let (mut kernel, mut memory) = setup();
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1");
    let readonly_status = CODE + 0x3000;
    memory
        .protect_user_pages(
            readonly_status,
            4096,
            xbox::memory::UserProtection::ReadOnly,
        )
        .unwrap();
    let alias = 0x8000_0000 | memory.physical_address(FILE_HANDLE).unwrap();
    for status in [readonly_status, alias] {
        frame(
            &mut kernel,
            &mut memory,
            202,
            &[FILE_HANDLE, 0x100001, FILE_ATTRIBUTES, status, 3, 0x800021],
        );
        let cpu = kernel.cpu;
        assert!(kernel.dispatch(202, &mut memory).is_err());
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(kernel.filesystem().open_count(), 0);
        assert_eq!(memory.read32(FILE_HANDLE).unwrap(), 0);
    }
    assert_eq!(open_directory(&mut kernel, &mut memory), 0x100);
}

#[test]
fn volume_short_or_readonly_buffer_does_not_partially_publish_data_or_iosb() {
    let (mut kernel, mut memory) = setup();
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1");
    let file = open_directory(&mut kernel, &mut memory);
    memory.write_bytes(FILE_STATUS, &[0xa5; 8]).unwrap();
    memory.write_bytes(VOLUME, &[0xa5; 24]).unwrap();
    let before = frame(
        &mut kernel,
        &mut memory,
        218,
        &[file, FILE_STATUS, VOLUME, 23, 3],
    );
    kernel.dispatch(218, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0004);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read32(VOLUME).unwrap(), 0xa5a5_a5a5);
    let readonly_info = CODE + 0x3000;
    memory
        .protect_user_pages(readonly_info, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    frame(
        &mut kernel,
        &mut memory,
        218,
        &[file, FILE_STATUS, readonly_info, 24, 3],
    );
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(218, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xa5a5_a5a5);
    assert_eq!(kernel.filesystem().open_count(), 1);
}

#[test]
fn guest_filesystem_profile_can_be_replaced_only_before_guest_startup() {
    let (mut kernel, mut memory) = setup();
    let replacement = xbox::vfs::GuestFs::new(
        xbox::vfs::VolumeProfile {
            allocation_units: 2048,
            bytes_per_sector: 512,
            sectors_per_allocation_unit: 32,
        },
        xbox::vfs::Limits::default(),
    )
    .unwrap();
    kernel.configure_filesystem(replacement.clone()).unwrap();
    file_attributes(&mut memory, 0, b"\\Device\\Harddisk0\\Partition1");
    let file = open_directory(&mut kernel, &mut memory);
    frame(
        &mut kernel,
        &mut memory,
        218,
        &[file, FILE_STATUS, VOLUME, 24, 3],
    );
    kernel.dispatch(218, &mut memory).unwrap();
    assert_eq!(memory.read32(VOLUME).unwrap(), 2048);
    assert!(kernel.configure_filesystem(replacement).is_err());
}

#[test]
fn symbolic_link_creation_preflights_both_names_and_changes_real_dos_resolution() {
    let (mut kernel, mut memory) = setup();
    let name = OUTPUT + 0x900;
    let target = OUTPUT + 0x940;
    counted_name(&mut memory, name, OUTPUT + 0x920, b"\\??\\D:");
    frame(&mut kernel, &mut memory, 67, &[name, 0xdead_0000]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(67, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    counted_name(
        &mut memory,
        target,
        OUTPUT + 0x960,
        b"\\Device\\Harddisk0\\Partition1",
    );
    let before = frame(&mut kernel, &mut memory, 67, &[name, target]);
    kernel.dispatch(67, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.cpu.regs[ESP], before);
    file_attributes(&mut memory, xbox::object::DOS_DEVICES_DIRECTORY, b"D:\\");
    let file = open_directory(&mut kernel, &mut memory);
    let before = frame(&mut kernel, &mut memory, 69, &[name]);
    kernel.dispatch(69, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.cpu.regs[ESP], before);
    frame(
        &mut kernel,
        &mut memory,
        218,
        &[file, FILE_STATUS, VOLUME, 24, 3],
    );
    kernel.dispatch(218, &mut memory).unwrap(); // Existing handle survives unlinking the DOS name.
    assert_eq!(kernel.cpu.regs[EAX], 0);
    frame(
        &mut kernel,
        &mut memory,
        202,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            3,
            0x800021,
        ],
    );
    kernel.dispatch(202, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_003a);
}

#[test]
fn dvd_open_without_an_attached_disc_stops_instead_of_inventing_a_status() {
    let (mut kernel, mut memory) = setup();
    let name = OUTPUT + 0x900;
    let target = OUTPUT + 0x940;
    counted_name(&mut memory, name, OUTPUT + 0x920, b"\\??\\D:");
    counted_name(&mut memory, target, OUTPUT + 0x960, b"\\Device\\CdRom0");
    frame(&mut kernel, &mut memory, 67, &[name, target]);
    kernel.dispatch(67, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    file_attributes(
        &mut memory,
        xbox::object::DOS_DEVICES_DIRECTORY,
        b"D:\\default.xbe",
    );
    frame(
        &mut kernel,
        &mut memory,
        202,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            3,
            0x800021,
        ],
    );
    let before = kernel.cpu;
    assert!(matches!(
        kernel.dispatch(202, &mut memory),
        Err(KernelError::Invalid(_))
    ));
    assert_eq!(kernel.cpu, before);
    assert_eq!(kernel.filesystem().open_count(), 0);
}

#[test]
fn create_file_ret36_openif_creates_a_real_title_directory_once_and_charges_quota() {
    let (mut kernel, mut memory) = setup();
    file_attributes(
        &mut memory,
        0,
        b"\\Device\\Harddisk0\\Partition1\\TDATA\\5443000d",
    );
    for (information, nodes) in [(xbox::vfs::FILE_CREATED, 4), (xbox::vfs::FILE_OPENED, 4)] {
        let before = frame(
            &mut kernel,
            &mut memory,
            190,
            &[
                FILE_HANDLE,
                0x100001,
                FILE_ATTRIBUTES,
                FILE_STATUS,
                0,
                0x80,
                3,
                3,
                0x4021,
            ],
        );
        kernel.dispatch(190, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[ESP], before);
        assert_eq!(kernel.cpu.eip, CODE + 0x400);
        assert_eq!(kernel.cpu.regs[EAX], 0);
        assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), information);
        assert_eq!(kernel.filesystem().node_count(), nodes);
        let file = memory.read32(FILE_HANDLE).unwrap();
        frame(
            &mut kernel,
            &mut memory,
            218,
            &[file, FILE_STATUS, VOLUME, 24, 3],
        );
        kernel.dispatch(218, &mut memory).unwrap();
        assert_eq!(memory.read32(VOLUME + 8).unwrap(), 4092);
        frame(&mut kernel, &mut memory, 187, &[file]);
        kernel.dispatch(187, &mut memory).unwrap();
    }
    assert_eq!(kernel.filesystem().open_count(), 0);
}

#[test]
fn create_file_rejects_unmodeled_attributes_and_initial_allocation_without_creating_nodes() {
    let (mut kernel, mut memory) = setup();
    file_attributes(
        &mut memory,
        0,
        b"\\Device\\Harddisk0\\Partition1\\TDATA\\5443000d",
    );
    let allocation = OUTPUT + 0xa00;
    memory.write32(allocation, 4096).unwrap();
    memory.write32(allocation + 4, 0).unwrap();
    for (allocation, attributes) in [(0, 0x10), (allocation, 0x80), (0xdead_0000, 0x80)] {
        frame(
            &mut kernel,
            &mut memory,
            190,
            &[
                FILE_HANDLE,
                0x100001,
                FILE_ATTRIBUTES,
                FILE_STATUS,
                allocation,
                attributes,
                3,
                3,
                0x4021,
            ],
        );
        let cpu = kernel.cpu;
        assert!(kernel.dispatch(190, &mut memory).is_err());
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(kernel.filesystem().node_count(), 3);
        assert_eq!(kernel.filesystem().open_count(), 0);
        assert_eq!(memory.read32(FILE_HANDLE).unwrap(), 0);
    }
    memory.write32(allocation, 0).unwrap();
    frame(
        &mut kernel,
        &mut memory,
        190,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            allocation,
            0,
            3,
            3,
            0x4021,
        ],
    );
    kernel.dispatch(190, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(
        memory.read32(FILE_STATUS + 4).unwrap(),
        xbox::vfs::FILE_CREATED
    );
    assert_eq!(memory.read32(FILE_HANDLE).unwrap(), 0x100);
}

#[test]
fn create_file_readonly_iosb_is_preflighted_before_directory_creation_or_handle_allocation() {
    let (mut kernel, mut memory) = setup();
    file_attributes(
        &mut memory,
        0,
        b"\\Device\\Harddisk0\\Partition1\\TDATA\\5443000d",
    );
    let readonly_status = CODE + 0x3000;
    memory
        .protect_user_pages(
            readonly_status,
            4096,
            xbox::memory::UserProtection::ReadOnly,
        )
        .unwrap();
    frame(
        &mut kernel,
        &mut memory,
        190,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            readonly_status,
            0,
            0x80,
            3,
            3,
            0x4021,
        ],
    );
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(190, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    assert_eq!(kernel.filesystem().node_count(), 3);
    assert_eq!(kernel.filesystem().open_count(), 0);
    frame(
        &mut kernel,
        &mut memory,
        190,
        &[
            FILE_HANDLE,
            0x100001,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            0,
            0x80,
            3,
            3,
            0x4021,
        ],
    );
    kernel.dispatch(190, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(FILE_HANDLE).unwrap(), 0x100);
    assert_eq!(
        memory.read32(FILE_STATUS + 4).unwrap(),
        xbox::vfs::FILE_CREATED
    );
}

#[test]
fn initialize_ansi_string_ret8_is_void_and_aliases_the_real_guest_string() {
    let (mut kernel, mut memory) = setup();
    let destination = OUTPUT + 0xb00;
    let source = CODE + 0x800;
    memory.write_bytes(source, b"\\Device\\CdRom0\0").unwrap();
    kernel.cpu.regs[EAX] = 0xdead_beef;
    let before = frame(&mut kernel, &mut memory, 289, &[destination, source]);
    kernel.dispatch(289, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0xdead_beef);
    assert_eq!(memory.read16(destination).unwrap(), 14);
    assert_eq!(memory.read16(destination + 2).unwrap(), 15);
    assert_eq!(memory.read32(destination + 4).unwrap(), source);
    memory.write8(source + 1, b'd').unwrap();
    assert_eq!(
        xbox::object::read_name(&memory, destination).unwrap().bytes[1],
        b'd'
    );
    frame(&mut kernel, &mut memory, 289, &[destination, 0xdead_0000]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(289, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    assert_eq!(memory.read32(destination + 4).unwrap(), source);
}

#[test]
fn equal_strings_ret12_uses_low_boolean_byte_and_exact_counted_data_without_guest_writes() {
    let (mut kernel, mut memory) = setup();
    let left = OUTPUT + 0xb00;
    let right = OUTPUT + 0xb10;
    counted_name(&mut memory, left, CODE + 0x800, b"A\0b");
    counted_name(&mut memory, right, CODE + 0x820, b"a\0B");
    // RtlEqualString compares Length bytes; MaximumLength is not its input.
    memory.write16(left + 2, 0).unwrap();
    memory.write16(right + 2, 0).unwrap();
    kernel.cpu.regs[EBX] = 0x1234_5678;
    let mut original = [0; 0x18];
    memory.read_bytes(left, &mut original).unwrap();
    for (boolean, expected) in [(0x100, 0), (0xffff_ff01, 1)] {
        let before = frame(&mut kernel, &mut memory, 279, &[left, right, boolean]);
        let flags = kernel.cpu.eflags;
        kernel.dispatch(279, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[ESP], before);
        assert_eq!(kernel.cpu.eip, CODE + 0x400);
        assert_eq!(kernel.cpu.regs[EAX], expected);
        assert_eq!(kernel.cpu.regs[EBX], 0x1234_5678);
        assert_eq!(kernel.cpu.eflags, flags);
        let mut after = [0; 0x18];
        memory.read_bytes(left, &mut after).unwrap();
        assert_eq!(after, original);
    }
    frame(&mut kernel, &mut memory, 279, &[0xdead_0000, right, 1]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(279, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
}

#[test]
fn system_title_metadata_uses_explicit_time_and_existing_openif_preserves_all_metadata() {
    let (mut kernel, mut memory) = setup();
    kernel
        .advance_time(
            &mut memory,
            xbox::timers::Clocks {
                interrupt_100ns: 10,
                system_100ns: 1000,
            },
        )
        .unwrap();
    let replacement = xbox::vfs::GuestFs::new(
        xbox::vfs::VolumeProfile {
            allocation_units: 4096,
            bytes_per_sector: 512,
            sectors_per_allocation_unit: 32,
        },
        xbox::vfs::Limits::default(),
    )
    .unwrap();
    kernel.configure_filesystem(replacement).unwrap();
    assert!(
        kernel
            .advance_time(
                &mut memory,
                xbox::timers::Clocks {
                    interrupt_100ns: 9,
                    system_100ns: 9999
                }
            )
            .is_err()
    );
    file_attributes(
        &mut memory,
        0,
        b"\\Device\\Harddisk0\\Partition1\\UDATA\\TitleMeta.xbx",
    );
    let mut first = None;
    for (attributes, expected) in [(4, xbox::vfs::FILE_CREATED), (0x80, xbox::vfs::FILE_OPENED)] {
        frame(
            &mut kernel,
            &mut memory,
            190,
            &[
                FILE_HANDLE,
                0x40100000,
                FILE_ATTRIBUTES,
                FILE_STATUS,
                0,
                attributes,
                1,
                3,
                0x22,
            ],
        );
        kernel.dispatch(190, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[EAX], 0);
        assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), expected);
        let file = memory.read32(FILE_HANDLE).unwrap();
        let info = kernel.file_information(file).unwrap();
        assert_eq!(info.attributes, 4);
        assert_eq!(
            (
                info.creation_time,
                info.last_access_time,
                info.last_write_time,
                info.change_time
            ),
            (1000, 1000, 1000, 1000)
        );
        assert_eq!(info.end_of_file, 0);
        if let Some(original) = first {
            assert_eq!(info, original);
        } else {
            first = Some(info);
        }
        frame(&mut kernel, &mut memory, 187, &[file]);
        kernel.dispatch(187, &mut memory).unwrap();
        assert_eq!(kernel.file_information(file), Err(0xc000_0008));
        kernel
            .advance_time(
                &mut memory,
                xbox::timers::Clocks {
                    interrupt_100ns: 20,
                    system_100ns: 2000,
                },
            )
            .unwrap();
    }
    assert_eq!(kernel.filesystem().node_count(), 4);
}

fn create_system_file(kernel: &mut Kernel, memory: &mut Memory) -> u32 {
    file_attributes(
        memory,
        0,
        b"\\Device\\Harddisk0\\Partition1\\UDATA\\TitleMeta.xbx",
    );
    frame(
        kernel,
        memory,
        190,
        &[
            FILE_HANDLE,
            0x40100000,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            0,
            4,
            1,
            3,
            0x22,
        ],
    );
    kernel.dispatch(190, memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    memory.read32(FILE_HANDLE).unwrap()
}

#[test]
fn query_file_network_information_ret20_publishes_real_attributes_times_and_sizes() {
    let (mut kernel, mut memory) = setup();
    let time = 0x0123_4567_89ab_cdef;
    kernel
        .advance_time(
            &mut memory,
            xbox::timers::Clocks {
                interrupt_100ns: 1,
                system_100ns: time,
            },
        )
        .unwrap();
    let file = create_system_file(&mut kernel, &mut memory);
    let info = kernel.file_information(file).unwrap();
    memory.write_bytes(VOLUME, &[0xa5; 64]).unwrap();
    let before = frame(
        &mut kernel,
        &mut memory,
        211,
        &[file, FILE_STATUS, VOLUME, 56, 34],
    );
    kernel.dispatch(211, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    for offset in [0, 8, 16, 24] {
        assert_eq!(
            u64::from(memory.read32(VOLUME + offset).unwrap())
                | (u64::from(memory.read32(VOLUME + offset + 4).unwrap()) << 32),
            time
        );
    }
    for offset in (32..48).step_by(4) {
        assert_eq!(memory.read32(VOLUME + offset).unwrap(), 0);
    }
    assert_eq!(memory.read32(VOLUME + 48).unwrap(), 4);
    assert_eq!(memory.read32(VOLUME + 52).unwrap(), 0);
    assert_eq!(memory.read32(VOLUME + 56).unwrap(), 0xa5a5_a5a5);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 56);
    assert_eq!(kernel.file_information(file).unwrap(), info); // Pure snapshot, no implicit read/access timestamp.
}

#[test]
fn query_file_metadata_short_protected_or_aliased_outputs_do_not_publish_partial_data() {
    let (mut kernel, mut memory) = setup();
    let file = create_system_file(&mut kernel, &mut memory);
    memory.write_bytes(FILE_STATUS, &[0xa5; 8]).unwrap();
    memory.write_bytes(VOLUME, &[0xa5; 56]).unwrap();
    let before = frame(
        &mut kernel,
        &mut memory,
        211,
        &[file, FILE_STATUS, VOLUME, 55, 34],
    );
    kernel.dispatch(211, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0004);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xa5a5_a5a5);
    let readonly = CODE + 0x3000;
    memory
        .protect_user_pages(readonly, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    let alias = 0x8000_0000 | memory.physical_address(FILE_STATUS).unwrap();
    for destination in [readonly, alias] {
        frame(
            &mut kernel,
            &mut memory,
            211,
            &[file, FILE_STATUS, destination, 56, 34],
        );
        let cpu = kernel.cpu;
        assert!(kernel.dispatch(211, &mut memory).is_err());
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xa5a5_a5a5);
        assert_eq!(memory.read32(VOLUME).unwrap(), 0xa5a5_a5a5);
    }
    frame(
        &mut kernel,
        &mut memory,
        211,
        &[file, FILE_STATUS, VOLUME, 56, 4],
    );
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(211, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    frame(
        &mut kernel,
        &mut memory,
        211,
        &[0xdead, FILE_STATUS, VOLUME, 56, 34],
    );
    kernel.dispatch(211, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0008);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xc000_0008);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 0);
    assert_eq!(memory.read32(VOLUME).unwrap(), 0xa5a5_a5a5);
}

#[test]
fn query_then_synchronous_write_ret32_copies_real_bytes_and_updates_metadata_quota_and_position() {
    let (mut kernel, mut memory) = setup();
    kernel
        .advance_time(
            &mut memory,
            xbox::timers::Clocks {
                interrupt_100ns: 10,
                system_100ns: 1000,
            },
        )
        .unwrap();
    let file = create_system_file(&mut kernel, &mut memory);
    frame(
        &mut kernel,
        &mut memory,
        211,
        &[file, FILE_STATUS, VOLUME, 56, 34],
    );
    kernel.dispatch(211, &mut memory).unwrap();
    assert_eq!(memory.read32(VOLUME + 40).unwrap(), 0);
    let source = CODE + 0x800;
    let mut bytes = [b'A'; 62];
    bytes[..2].copy_from_slice(&[0xff, 0xfe]);
    memory.write_bytes(source, &bytes).unwrap();
    kernel
        .advance_time(
            &mut memory,
            xbox::timers::Clocks {
                interrupt_100ns: 20,
                system_100ns: 2000,
            },
        )
        .unwrap();
    let before = frame(
        &mut kernel,
        &mut memory,
        236,
        &[file, 0, 0, 0, FILE_STATUS, source, 62, 0],
    );
    kernel.dispatch(236, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 62);
    let info = kernel.file_information(file).unwrap();
    assert_eq!(
        (info.end_of_file, info.position, info.allocation_size),
        (62, 62, 16384)
    );
    assert_eq!(
        (
            info.creation_time,
            info.last_access_time,
            info.last_write_time,
            info.change_time
        ),
        (1000, 1000, 2000, 2000)
    );
    assert_eq!(info.attributes, 4);
    let mut original = [0; 62];
    memory.read_bytes(source, &mut original).unwrap();
    assert_eq!(original, bytes);
    frame(
        &mut kernel,
        &mut memory,
        211,
        &[file, FILE_STATUS, VOLUME, 56, 34],
    );
    kernel.dispatch(211, &mut memory).unwrap();
    assert_eq!(memory.read32(VOLUME + 32).unwrap(), 16384);
    assert_eq!(memory.read32(VOLUME + 40).unwrap(), 62);
    // Inspect a clone through the filesystem's actual read implementation;
    // no NtReadFile bridge or host filesystem is needed to prove the copy.
    let mut snapshot = kernel.filesystem().clone();
    let read = snapshot
        .open(xbox::vfs::OpenRequest {
            root: xbox::vfs::Root::Namespace,
            path: b"\\Device\\Harddisk0\\Partition1\\UDATA\\TitleMeta.xbx",
            case_insensitive: true,
            desired_access: 0x100001,
            share_access: 3,
            options: 0x60,
            disposition: xbox::vfs::Disposition::Open,
            file_attributes: 0,
        })
        .unwrap();
    let mut actual = [0; 62];
    assert_eq!(snapshot.read(read.id, None, &mut actual).unwrap(), 62);
    assert_eq!(actual, bytes);
}

#[test]
fn write_preflights_iosb_source_offset_and_completion_before_any_file_side_effect() {
    let (mut kernel, mut memory) = setup();
    let file = create_system_file(&mut kernel, &mut memory);
    let source = CODE + 0x800;
    memory.write_bytes(source, &[0x41; 62]).unwrap();
    let readonly = CODE + 0x3000;
    memory
        .protect_user_pages(readonly, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    let original = kernel.file_information(file).unwrap();
    for args in [
        [file, 0, 0, 0, readonly, source, 62, 0],
        [file, 0, 0, 0, FILE_STATUS, 0xdead_0000, 62, 0],
        [file, 0, 0, 0, FILE_STATUS, source, 62, 0xdead_0000],
        [file, 1, 0, 0, FILE_STATUS, source, 62, 0],
        [file, 0, 1, 0, FILE_STATUS, source, 62, 0],
        [file, 0, 0, 1, FILE_STATUS, source, 62, 0],
    ] {
        frame(&mut kernel, &mut memory, 236, &args);
        let cpu = kernel.cpu;
        assert!(kernel.dispatch(236, &mut memory).is_err());
        assert_eq!(kernel.cpu, cpu);
        assert_eq!(kernel.file_information(file).unwrap(), original);
    }
    frame(
        &mut kernel,
        &mut memory,
        236,
        &[file, 0, 0, 0, FILE_STATUS, 0, 0, 0],
    );
    kernel.dispatch(236, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 0);
    assert_eq!(kernel.file_information(file).unwrap(), original);
    frame(
        &mut kernel,
        &mut memory,
        236,
        &[file, 0, 0, 0, FILE_STATUS, 0, 0x100001, 0],
    );
    kernel.dispatch(236, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_009a);
    assert_eq!(kernel.file_information(file).unwrap(), original);
}

#[test]
fn disk_full_write_returns_real_status_without_changing_eof_metadata_or_position() {
    let (mut kernel, mut memory) = setup();
    kernel
        .configure_filesystem(
            xbox::vfs::GuestFs::new(
                xbox::vfs::VolumeProfile {
                    allocation_units: 3,
                    bytes_per_sector: 512,
                    sectors_per_allocation_unit: 32,
                },
                xbox::vfs::Limits::default(),
            )
            .unwrap(),
        )
        .unwrap();
    let file = create_system_file(&mut kernel, &mut memory);
    let info = kernel.file_information(file).unwrap();
    let source = CODE + 0x800;
    memory.write_bytes(source, &[0x41; 62]).unwrap();
    memory
        .protect_user_pages(CODE, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    frame(
        &mut kernel,
        &mut memory,
        236,
        &[file, 0, 0, 0, FILE_STATUS, source, 62, 0],
    );
    kernel.dispatch(236, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_007f);
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), 0xc000_007f);
    assert_eq!(memory.read32(FILE_STATUS + 4).unwrap(), 0);
    assert_eq!(kernel.file_information(file).unwrap(), info);
}
fn section_source() -> (xbox::xbe::Executable, std::sync::Arc<[u8]>) {
    let mut bytes = vec![0; 0x2200];
    bytes[..4].copy_from_slice(b"XBEH");
    fn put(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    for (at, value) in [
        (0x104, CODE),
        (0x108, 0x1000),
        (0x10c, 0x14000),
        (0x110, 0x178),
        (0x11c, 3),
        (0x120, CODE + 0x200),
        (0x128, (CODE + 0x1000) ^ 0xa8fc_57ab),
        (0x130, 0x10000),
        (0x158, 0x5b6d_40b6),
    ] {
        put(&mut bytes, at, value);
    }
    for (index, flags, address, size, raw, name, head, tail) in [
        (
            0,
            6,
            CODE + 0x1000,
            0x100,
            0x1000,
            CODE + 0x300,
            CODE + 0x380,
            CODE + 0x380,
        ),
        (
            1,
            1,
            0x20000,
            0x1800,
            0x2000,
            CODE + 0x310,
            CODE + 0x382,
            CODE + 0x384,
        ),
        (
            2,
            1,
            0x21800,
            0x1800,
            0x2100,
            CODE + 0x320,
            CODE + 0x384,
            CODE + 0x386,
        ),
    ] {
        let at = 0x200 + index * 56;
        for (offset, value) in [
            (0, flags),
            (4, address),
            (8, size),
            (12, raw),
            (16, 0x100),
            (20, name),
            (28, head),
            (32, tail),
        ] {
            put(&mut bytes, at + offset, value);
        }
    }
    bytes[0x300..0x306].copy_from_slice(b".boot\0");
    bytes[0x310..0x313].copy_from_slice(b".a\0");
    bytes[0x320..0x323].copy_from_slice(b".b\0");
    bytes[0x1000] = 0xc3;
    bytes[0x2000..0x2100].fill(0xa5);
    bytes[0x2100..0x2200].fill(0xb6);
    let executable = xbox::xbe::parse(&bytes).unwrap();
    (executable, bytes.into())
}

fn kernel_with_sections() -> (Kernel, Memory, xbox::xbe::Executable, std::sync::Arc<[u8]>) {
    let (executable, source) = section_source();
    let mut memory = Memory::new();
    memory
        .reserve_image(
            executable.base,
            executable.image_size,
            executable.header_size,
        )
        .unwrap();
    memory
        .map_virtual_zeroed(executable.base, executable.header_size)
        .unwrap();
    memory
        .write_bytes(executable.base, &source[..executable.header_size as usize])
        .unwrap();
    memory
        .map_virtual_zeroed(STACK_LIMIT, STACK_TOP - STACK_LIMIT)
        .unwrap();
    let mut sections = xbox::sections::Sections::new(&executable, source.clone()).unwrap();
    sections.preload(&mut memory).unwrap();
    let cpu = Cpu::new(executable.entry, STACK_TOP - 16);
    let mut kernel = Kernel::new(&mut memory, cpu, STACK_TOP, STACK_LIMIT).unwrap();
    kernel.install_sections(sections).unwrap();
    (kernel, memory, executable, source)
}

#[test]
fn section_pointer_load_ret4_counts_real_references_and_unloads_only_unshared_pages() {
    let (mut kernel, mut memory, _, _) = kernel_with_sections();
    let first = CODE + 0x238;
    let second = CODE + 0x270;
    assert_eq!(memory.read32(CODE + 0x200 + 24).unwrap(), 1);
    assert_eq!(memory.read16(CODE + 0x380).unwrap(), 2); // Same head/tail WORD counted twice.
    assert!(!memory.is_ram_mapped(0x20000));
    let before = frame(&mut kernel, &mut memory, 327, &[first]);
    kernel.dispatch(327, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(memory.read32(first + 24).unwrap(), 1);
    assert_eq!(memory.read16(CODE + 0x382).unwrap(), 1);
    assert_eq!(memory.read16(CODE + 0x384).unwrap(), 1);
    assert_eq!(memory.read8(0x20000).unwrap(), 0xa5);
    assert_eq!(memory.read8(0x20100).unwrap(), 0); // Real zero-filled BSS.
    memory.write8(0x20020, 0xcc).unwrap();
    memory.write8(0x21020, 0xdd).unwrap();
    frame(&mut kernel, &mut memory, 327, &[first]);
    kernel.dispatch(327, &mut memory).unwrap();
    assert_eq!(memory.read32(first + 24).unwrap(), 2);
    assert_eq!(memory.read16(CODE + 0x382).unwrap(), 1);
    assert_eq!(memory.read8(0x20020).unwrap(), 0xcc); // Reload does not overwrite a live section.
    frame(&mut kernel, &mut memory, 327, &[second]);
    kernel.dispatch(327, &mut memory).unwrap();
    assert_eq!(memory.read16(CODE + 0x384).unwrap(), 2);
    assert_eq!(memory.read8(0x21800).unwrap(), 0xb6);
    assert_eq!(memory.read8(0x21020).unwrap(), 0xdd); // Loading B preserves A's bytes in the shared page.
    for expected in [1, 0] {
        let before = frame(&mut kernel, &mut memory, 328, &[first]);
        kernel.dispatch(328, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[ESP], before);
        assert_eq!(kernel.cpu.regs[EAX], 0);
        assert_eq!(memory.read32(first + 24).unwrap(), expected);
    }
    assert!(!memory.is_ram_mapped(0x20000));
    assert!(memory.is_ram_mapped(0x21000));
    assert_eq!(memory.read8(0x21020).unwrap(), 0xdd); // Final unload never zeroes retained shared bytes.
    assert_eq!(memory.read16(CODE + 0x384).unwrap(), 1);
    frame(&mut kernel, &mut memory, 328, &[second]);
    kernel.dispatch(328, &mut memory).unwrap();
    assert!(!memory.is_ram_mapped(0x21000));
    assert!(!memory.is_ram_mapped(0x22000));
    assert!(memory.is_image_reserved(0x21000));
    memory.write32(CODE + 0x420, 0x20000).unwrap();
    memory.write32(CODE + 0x424, 4096).unwrap();
    frame(
        &mut kernel,
        &mut memory,
        184,
        &[CODE + 0x420, 0, CODE + 0x424, 0x2000, 4],
    );
    kernel.dispatch(184, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0018); // The heap cannot claim an unloaded XBE image slot.
}

#[test]
fn section_invalid_pointer_underflow_and_counter_corruption_are_not_fabricated_loads() {
    let (mut kernel, mut memory, _, _) = kernel_with_sections();
    let first = CODE + 0x238;
    for wrong in [0x100, first + 4, 0xdead_0000] {
        frame(&mut kernel, &mut memory, 327, &[wrong]);
        kernel.dispatch(327, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[EAX], 0xc000_0008);
        assert_eq!(memory.read32(first + 24).unwrap(), 0);
        assert!(!memory.is_ram_mapped(0x20000));
    }
    frame(&mut kernel, &mut memory, 328, &[first]);
    kernel.dispatch(328, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_000d);
    frame(&mut kernel, &mut memory, 328, &[first + 4]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(328, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    memory.write32(first + 24, u32::MAX).unwrap();
    frame(&mut kernel, &mut memory, 327, &[first]);
    let cpu = kernel.cpu;
    let mapped = memory.mapped_bytes();
    assert!(kernel.dispatch(327, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(memory.read32(first + 24).unwrap(), u32::MAX);
}

#[test]
fn sections_install_requires_preload_once_during_cold_boot_and_no_manager_is_explicit() {
    let (mut kernel, mut memory) = setup();
    let (executable, source) = section_source();
    let uninitialized = xbox::sections::Sections::new(&executable, source).unwrap();
    assert!(kernel.install_sections(uninitialized).is_err());
    frame(&mut kernel, &mut memory, 327, &[CODE + 0x238]);
    let cpu = kernel.cpu;
    assert!(kernel.dispatch(327, &mut memory).is_err());
    assert_eq!(kernel.cpu, cpu);
    let (mut kernel, _, executable, source) = kernel_with_sections();
    let duplicate = xbox::sections::Sections::new(&executable, source).unwrap();
    assert!(kernel.install_sections(duplicate).is_err());
}

#[test]
fn base_priority_increments_start_at_zero_and_return_the_previous_one() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, true, CODE + 0x200, 0);
    let object = kernel.thread_info(child).unwrap().object;
    let call = |kernel: &mut Kernel, memory: &mut Memory, ordinal: u32, arguments: &[u32]| {
        frame(kernel, memory, ordinal, arguments);
        let outcome = kernel.dispatch(ordinal, memory);
        (outcome, kernel.cpu.regs[EAX] as i32)
    };
    // KeQueryBasePriorityThread(Thread) and KeSetBasePriorityThread(Thread,
    // Increment), which returns the increment it replaces.
    assert_eq!(call(&mut kernel, &mut memory, 124, &[object]).1, 0);
    let (outcome, old) = call(&mut kernel, &mut memory, 143, &[object, 2]);
    assert_eq!((outcome.unwrap(), old), (KernelOutcome::Continue, 0));
    assert_eq!(kernel.thread_info(child).unwrap().base_priority, 10);
    assert_eq!(call(&mut kernel, &mut memory, 124, &[object]).1, 2);
    let (_, old) = call(&mut kernel, &mut memory, 143, &[object, (-2i32) as u32]);
    assert_eq!(old, 2);
    assert_eq!(kernel.thread_info(child).unwrap().base_priority, 6);
    assert_eq!(call(&mut kernel, &mut memory, 124, &[object]).1, -2);
    // The first thread is untouched; 16 and -16 (TIME_CRITICAL and IDLE) saturate at 15 and 1, an
    // increment beyond them or an address that is no thread stops the run.
    assert_eq!(kernel.thread_info(4).unwrap().base_priority, 8);
    assert_eq!(call(&mut kernel, &mut memory, 143, &[object, 16]).1, -2);
    assert_eq!(kernel.thread_info(child).unwrap().base_priority, 15);
    assert_eq!(
        call(&mut kernel, &mut memory, 143, &[object, (-16i32) as u32]).1,
        7
    );
    assert_eq!(kernel.thread_info(child).unwrap().base_priority, 1);
    assert!(
        call(&mut kernel, &mut memory, 143, &[object, 17])
            .0
            .is_err()
    );
    assert!(
        call(&mut kernel, &mut memory, 143, &[object + 4, 0])
            .0
            .is_err()
    );
    assert!(
        call(&mut kernel, &mut memory, 124, &[object + 4])
            .0
            .is_err()
    );
}

#[test]
fn disable_boost_returns_the_previous_flag() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, true, CODE + 0x200, 0);
    let object = kernel.thread_info(child).unwrap().object;
    for (disable, previous) in [(1, 0), (1, 1), (0, 1), (0, 0)] {
        frame(&mut kernel, &mut memory, 144, &[object, disable]);
        assert_eq!(
            kernel.dispatch(144, &mut memory).unwrap(),
            KernelOutcome::Continue
        );
        assert_eq!(kernel.cpu.regs[EAX], previous);
    }
    assert!(!kernel.thread_info(child).unwrap().disable_boost);
    frame(&mut kernel, &mut memory, 144, &[object + 4, 1]);
    assert!(kernel.dispatch(144, &mut memory).is_err());
}

#[test]
fn a_running_thread_can_be_suspended_and_resumed_by_another() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, false, 0, 0x77);
    let handle = memory.read32(HANDLE).unwrap();
    assert_eq!(kernel.thread_info(child).unwrap().state, ThreadState::Ready);
    // NtSuspendThread(Handle, &Previous), twice: the count rises and the thread
    // is not scheduled.
    for previous in 0..2 {
        frame(&mut kernel, &mut memory, 231, &[handle, OUTPUT + 8]);
        assert_eq!(
            kernel.dispatch(231, &mut memory).unwrap(),
            KernelOutcome::Continue
        );
        assert_eq!(kernel.cpu.regs[EAX], 0);
        assert_eq!(memory.read32(OUTPUT + 8), Ok(previous));
    }
    assert_eq!(
        kernel.thread_info(child).unwrap().state,
        ThreadState::Suspended
    );
    assert_eq!(kernel.thread_info(child).unwrap().suspend_count, 2);
    for _ in 0..3 {
        kernel.schedule(&mut memory).unwrap();
        assert_eq!(kernel.current_thread_id(), Some(4));
    }
    // One resume leaves it suspended; the second makes it ready.
    for left in [1, 0] {
        frame(&mut kernel, &mut memory, 224, &[handle, 0]);
        kernel.dispatch(224, &mut memory).unwrap();
        assert_eq!(kernel.thread_info(child).unwrap().suspend_count, left);
    }
    assert_eq!(kernel.thread_info(child).unwrap().state, ThreadState::Ready);
    // A handle that is not open.
    frame(&mut kernel, &mut memory, 231, &[0x999, 0]);
    kernel.dispatch(231, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0xc000_0008);
}

#[test]
fn a_thread_that_suspends_itself_returns_when_another_resumes_it() {
    let (mut kernel, mut memory) = setup();
    let child = create(&mut kernel, &mut memory, false, CODE + 0x200, 0x55);
    let handle = memory.read32(HANDLE).unwrap();
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(child));
    // The child's own handle is the pseudo-handle NtCurrentThread() in a real
    // title; here the parent's handle value names it, which the kernel
    // resolves the same way. NtSuspendThread(self, &Previous) blocks it and
    // switches to the parent.
    let before = kernel.cpu.regs[ESP];
    frame(&mut kernel, &mut memory, 231, &[handle, OUTPUT + 8]);
    kernel.dispatch(231, &mut memory).unwrap();
    assert_eq!(memory.read32(OUTPUT + 8), Ok(0));
    assert_eq!(
        kernel.thread_info(child).unwrap().state,
        ThreadState::Suspended
    );
    assert_eq!(kernel.current_thread_id(), Some(4));
    for _ in 0..3 {
        kernel.schedule(&mut memory).unwrap();
        assert_eq!(kernel.current_thread_id(), Some(4));
    }
    // The parent resumes it (previous count 1); it runs on after the call.
    frame(&mut kernel, &mut memory, 224, &[handle, OUTPUT + 12]);
    kernel.dispatch(224, &mut memory).unwrap();
    assert_eq!(memory.read32(OUTPUT + 12), Ok(1));
    kernel.schedule(&mut memory).unwrap();
    assert_eq!(kernel.current_thread_id(), Some(child));
    assert_eq!(kernel.cpu.regs[EAX], 0);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[ESP], before);
}

#[test]
fn a_kernel_stack_is_zeroed_page_rounded_and_returned_by_its_top() {
    let (mut kernel, mut memory) = setup();
    let create_stack = |kernel: &mut Kernel, memory: &mut Memory, bytes: u32, debugger: u32| {
        frame(kernel, memory, 169, &[bytes, debugger]);
        let outcome = kernel.dispatch(169, memory);
        (outcome, kernel.cpu.regs[EAX])
    };
    let (outcome, top) = create_stack(&mut kernel, &mut memory, 0x2800, 0);
    assert_eq!(outcome.unwrap(), KernelOutcome::Continue);
    assert_eq!(top % 0x1000, 0);
    // 0x2800 bytes round up to three pages, all of them writable and zero.
    for at in [top - 0x3000, top - 4] {
        assert_eq!(memory.read32(at), Ok(0));
        memory.write32(at, 0x1234).unwrap();
    }
    let (_, second) = create_stack(&mut kernel, &mut memory, 0x1000, 0);
    assert_ne!(second, 0);
    assert!(second - 0x1000 >= top || second <= top - 0x3000);
    // MmDeleteKernelStack(EndAddress, BaseAddress): the top it returned, with
    // the top or the bottom as the base; twice, or another address, stops.
    let delete = |kernel: &mut Kernel, memory: &mut Memory, end: u32, base: u32| {
        frame(kernel, memory, 170, &[end, base]);
        kernel.dispatch(170, memory)
    };
    assert!(delete(&mut kernel, &mut memory, top - 0x1000, top - 0x3000).is_err());
    assert!(delete(&mut kernel, &mut memory, top, top - 0x1000).is_err());
    assert_eq!(
        delete(&mut kernel, &mut memory, top, top - 0x3000).unwrap(),
        KernelOutcome::Continue
    );
    assert!(delete(&mut kernel, &mut memory, top, top - 0x3000).is_err());
    assert_eq!(
        delete(&mut kernel, &mut memory, second, second).unwrap(),
        KernelOutcome::Continue
    );
    // Nothing for no bytes or a debugger thread.
    assert!(create_stack(&mut kernel, &mut memory, 0, 0).0.is_err());
    assert!(create_stack(&mut kernel, &mut memory, 0x1000, 1).0.is_err());
}

const DIR_BUFFER: u32 = OUTPUT + 0xc00;
const DIR_PATTERN: u32 = OUTPUT + 0xe00;
const WRITE_DATA: u32 = OUTPUT + 0xf00;

/// NtCreateFile(OpenIf) of `path` with the given attributes and options; the
/// handle it returns.
fn create_on_volume(
    kernel: &mut Kernel,
    memory: &mut Memory,
    path: &[u8],
    attributes: u32,
    options: u32,
) -> u32 {
    file_attributes(memory, 0, path);
    frame(
        kernel,
        memory,
        190,
        &[
            FILE_HANDLE,
            0xc010_0006,
            FILE_ATTRIBUTES,
            FILE_STATUS,
            0,
            attributes,
            3,
            3,
            options,
        ],
    );
    kernel.dispatch(190, memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0, "{}", String::from_utf8_lossy(path));
    memory.read32(FILE_HANDLE).unwrap()
}

/// NtQueryDirectoryFile(class 1) on `handle`: the status, and the entry at
/// DIR_BUFFER as (name, attributes, end of file, allocation size, times).
fn scan(
    kernel: &mut Kernel,
    memory: &mut Memory,
    handle: u32,
    pattern: Option<&[u8]>,
    restart: u32,
) -> (u32, Option<(Vec<u8>, u32, u64, u64, [u64; 4])>) {
    let pattern_address = match pattern {
        Some(text) => {
            counted_name(memory, DIR_PATTERN, DIR_PATTERN + 0x10, text);
            DIR_PATTERN
        }
        None => 0,
    };
    memory.fill_bytes(DIR_BUFFER, 0x100, 0xee).unwrap();
    frame(
        kernel,
        memory,
        207,
        &[
            handle,
            0,
            0,
            0,
            FILE_STATUS,
            DIR_BUFFER,
            0x100,
            1,
            pattern_address,
            restart,
        ],
    );
    kernel.dispatch(207, memory).unwrap();
    let status = kernel.cpu.regs[EAX];
    assert_eq!(memory.read32(FILE_STATUS).unwrap(), status);
    if status != 0 {
        return (status, None);
    }
    let read64 = |at: u32| {
        u64::from(memory.read32(at).unwrap()) | u64::from(memory.read32(at + 4).unwrap()) << 32
    };
    let length = memory.read32(DIR_BUFFER + 60).unwrap() as usize;
    assert_eq!(
        memory.read32(FILE_STATUS + 4).unwrap() as usize,
        64 + length
    );
    let mut name = vec![0; length];
    memory.read_bytes(DIR_BUFFER + 64, &mut name).unwrap();
    (
        0,
        Some((
            name,
            memory.read32(DIR_BUFFER + 56).unwrap(),
            read64(DIR_BUFFER + 40),
            read64(DIR_BUFFER + 48),
            [
                read64(DIR_BUFFER + 8),
                read64(DIR_BUFFER + 16),
                read64(DIR_BUFFER + 24),
                read64(DIR_BUFFER + 32),
            ],
        )),
    )
}

#[test]
fn a_volume_directory_lists_in_creation_order_with_its_files_metadata() {
    let (mut kernel, mut memory) = setup();
    let root = b"\\Device\\Harddisk0\\Partition1\\";
    // Created beta (5 bytes, archive), Alpha.dat (empty, hidden) and a directory.
    let beta = create_on_volume(
        &mut kernel,
        &mut memory,
        &[&root[..], b"beta.txt"].concat(),
        0x20,
        0x60,
    );
    memory.write_bytes(WRITE_DATA, b"hello").unwrap();
    frame(
        &mut kernel,
        &mut memory,
        236,
        &[beta, 0, 0, 0, FILE_STATUS, WRITE_DATA, 5, 0],
    );
    kernel.dispatch(236, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    create_on_volume(
        &mut kernel,
        &mut memory,
        &[&root[..], b"Alpha.dat"].concat(),
        0x02,
        0x60,
    );
    create_on_volume(
        &mut kernel,
        &mut memory,
        &[&root[..], b"zeta"].concat(),
        0x80,
        0x21,
    );
    file_attributes(&mut memory, 0, root);
    let dir = open_directory(&mut kernel, &mut memory);
    // No pattern: all of them, in the order they were made (FATX's), not by
    // name: the TDATA and UDATA directories the volume starts with, then the three.
    let (status, tdata) = scan(&mut kernel, &mut memory, dir, None, 0);
    let (name, attributes, end, _, _) = tdata.unwrap();
    assert_eq!(
        (status, name.as_slice(), attributes, end),
        (0, &b"TDATA"[..], 0x10, 0)
    );
    let (status, udata) = scan(&mut kernel, &mut memory, dir, None, 0);
    assert_eq!((status, udata.unwrap().0.as_slice()), (0, &b"UDATA"[..]));
    let (status, first) = scan(&mut kernel, &mut memory, dir, None, 0);
    let (name, attributes, end, allocation, _) = first.unwrap();
    assert_eq!(
        (status, name.as_slice(), attributes, end, allocation),
        (0, &b"beta.txt"[..], 0x20, 5, 16384)
    );
    let (_, second) = scan(&mut kernel, &mut memory, dir, None, 0);
    let (name, attributes, end, _, _) = second.unwrap();
    assert_eq!(
        (name.as_slice(), attributes, end),
        (&b"Alpha.dat"[..], 0x02, 0)
    );
    let (_, third) = scan(&mut kernel, &mut memory, dir, None, 0);
    let (name, attributes, end, _, _) = third.unwrap();
    assert_eq!((name.as_slice(), attributes, end), (&b"zeta"[..], 0x10, 0));
    // Done, until a restart; a pattern on a restart filters (case folded).
    assert_eq!(scan(&mut kernel, &mut memory, dir, None, 0).0, 0x8000_0006);
    let (status, hit) = scan(&mut kernel, &mut memory, dir, Some(b"ALPHA.*"), 1);
    assert_eq!((status, hit.unwrap().0.as_slice()), (0, &b"Alpha.dat"[..]));
    assert_eq!(scan(&mut kernel, &mut memory, dir, None, 0).0, 0x8000_0006);
    assert_eq!(
        scan(&mut kernel, &mut memory, dir, Some(b"*.zip"), 1).0,
        0xc000_000f
    );
    // Closing the handle drops the scan: a new handle starts at the first entry.
    frame(&mut kernel, &mut memory, 187, &[dir]);
    kernel.dispatch(187, &mut memory).unwrap();
    file_attributes(&mut memory, 0, root);
    let again = open_directory(&mut kernel, &mut memory);
    let (_, first) = scan(&mut kernel, &mut memory, again, None, 0);
    assert_eq!(first.unwrap().0, b"TDATA");
    // A file is no directory.
    let (status, _) = scan(&mut kernel, &mut memory, beta, None, 0);
    assert_eq!(status, 0xc000_000d);
}

#[test]
fn virtual_memory_is_decommitted_then_released_through_its_pointers() {
    let (mut kernel, mut memory) = setup();
    let base = OUTPUT + 0x400;
    let size = OUTPUT + 0x404;
    // Reserve and commit three pages, then write into the middle one.
    memory.write32(base, 0).unwrap();
    memory.write32(size, 0x3000).unwrap();
    frame(&mut kernel, &mut memory, 184, &[base, 0, size, 0x3000, 4]);
    kernel.dispatch(184, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    let region = memory.read32(base).unwrap();
    memory.write32(region + 0x1000, 0xabcd).unwrap();
    let free = |kernel: &mut Kernel, memory: &mut Memory, at: u32, length: u32, kind: u32| {
        memory.write32(base, at).unwrap();
        memory.write32(size, length).unwrap();
        frame(kernel, memory, 199, &[base, size, kind]);
        kernel.dispatch(199, memory).unwrap();
        kernel.cpu.regs[EAX]
    };
    // Decommit the middle page (an address inside it, a size under a page):
    // the pages freed come back page-aligned.
    assert_eq!(
        free(&mut kernel, &mut memory, region + 0x1234, 0x100, 0x4000),
        0
    );
    assert_eq!(memory.read32(base), Ok(region + 0x1000));
    assert_eq!(memory.read32(size), Ok(0x1000));
    assert!(memory.read32(region + 0x1000).is_err());
    assert_eq!(memory.read32(region), Ok(0));
    // Neither a bad type nor a range nobody reserved is freed.
    assert_eq!(
        free(&mut kernel, &mut memory, region, 0x1000, 0x1000),
        0xc000_000d
    );
    assert_eq!(
        free(&mut kernel, &mut memory, 0x6000_0000, 0x1000, 0x8000),
        0xc000_00a0
    );
    // Release the whole region from its base with a size of 0.
    assert_eq!(free(&mut kernel, &mut memory, region, 0, 0x8000), 0);
    assert_eq!(memory.read32(base), Ok(region));
    assert_eq!(memory.read32(size), Ok(0x3000));
    assert!(memory.read32(region).is_err());
    // Released memory is gone: a second release finds nothing.
    assert_eq!(
        free(&mut kernel, &mut memory, region, 0, 0x8000),
        0xc000_00a0
    );
}

#[test]
fn ready_threads_rotate_only_among_the_highest_priority() {
    let (mut kernel, mut memory) = setup();
    let first = create(&mut kernel, &mut memory, false, CODE + 0x200, 0);
    let second = create(&mut kernel, &mut memory, false, CODE + 0x220, 0);
    let promote = |kernel: &mut Kernel, memory: &mut Memory, id| {
        let object = kernel.thread_info(id).unwrap().object;
        frame(kernel, memory, 143, &[object, 2]);
        kernel.dispatch(143, memory).unwrap();
    };
    promote(&mut kernel, &mut memory, second);
    for _ in 0..2 {
        kernel.schedule(&mut memory).unwrap();
        assert_eq!(kernel.current_thread_id(), Some(second));
    }
    promote(&mut kernel, &mut memory, first);
    for id in [first, second, first] {
        kernel.schedule(&mut memory).unwrap();
        assert_eq!(kernel.current_thread_id(), Some(id));
    }
}

#[test]
fn synchronize_execution_calls_guest_at_interrupt_irql_and_restores_caller() {
    let (mut kernel, mut memory) = setup();
    memory.write8(OUTPUT + 12, 24).unwrap();
    memory.write8(KPCR_ADDRESS + 0x24, 2).unwrap();
    let before = frame(
        &mut kernel,
        &mut memory,
        153,
        &[OUTPUT, CODE + 0x100, 0xab01],
    );
    kernel.dispatch(153, &mut memory).unwrap();
    assert_eq!(memory.read8(KPCR_ADDRESS + 0x24), Ok(24));
    for _ in 0..3 {
        kernel.cpu.step(&mut memory).unwrap();
    }
    assert_eq!(memory.read32(OUTPUT + 0x10), Ok(0xab01));
    kernel.dispatch_return(&mut memory).unwrap();
    assert_eq!(memory.read8(KPCR_ADDRESS + 0x24), Ok(2));
    assert_eq!(kernel.cpu.regs[ESP], before);
    assert_eq!(kernel.cpu.eip, CODE + 0x400);
    assert_eq!(kernel.cpu.regs[EAX], 1);
}

#[test]
fn sha_context_can_be_copied_mid_message_and_finishes_at_block_boundary() {
    let (mut kernel, mut memory) = setup();
    let ctx = OUTPUT;
    let copy = ctx + 128;
    let data = copy + 128;
    let digest = data + 128;
    let message = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    memory.write_bytes(data, message).unwrap();
    memory.write_bytes(ctx, &[0x55; 128]).unwrap();
    let mut invoke = |mem: &mut Memory, ord, args: &[u32]| {
        let sp = frame(&mut kernel, mem, ord, args);
        kernel.dispatch(ord, mem).unwrap();
        assert_eq!(kernel.cpu.regs[ESP], sp);
    };
    invoke(&mut memory, 335, &[ctx]);
    invoke(&mut memory, 336, &[ctx, 0, 0]);
    invoke(&mut memory, 336, &[ctx, data, 3]);
    let mut state = [0; 128];
    memory.read_bytes(ctx, &mut state).unwrap();
    assert_eq!(&state[..24], &[0x55; 24]);
    assert_eq!(&state[116..], &[0x55; 12]);
    memory.write_bytes(copy, &state).unwrap();
    invoke(&mut memory, 337, &[ctx, digest]);
    let mut got = [0; 20];
    memory.read_bytes(digest, &mut got).unwrap();
    assert_eq!(
        got,
        [
            0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
            0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
        ]
    );
    invoke(
        &mut memory,
        336,
        &[copy, data + 3, message.len() as u32 - 3],
    );
    invoke(&mut memory, 337, &[copy, digest]);
    memory.read_bytes(digest, &mut got).unwrap();
    assert_eq!(
        got,
        [
            0x84, 0x98, 0x3e, 0x44, 0x1c, 0x3b, 0xd2, 0x6e, 0xba, 0xae, 0x4a, 0xa1, 0xf9, 0x51,
            0x29, 0xe5, 0xe5, 0x46, 0x70, 0xf1
        ]
    );
}

#[test]
fn hmac_combines_both_guest_buffers() {
    let (mut kernel, mut memory) = setup();
    let (key, a, b, out) = (OUTPUT, OUTPUT + 64, OUTPUT + 128, OUTPUT + 192);
    memory.write_bytes(key, &[0x0b; 20]).unwrap();
    memory.write_bytes(a, b"Hi ").unwrap();
    memory.write_bytes(b, b"There").unwrap();
    let sp = frame(&mut kernel, &mut memory, 340, &[key, 20, a, 3, b, 5, out]);
    kernel.dispatch(340, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[ESP], sp);
    let mut got = [0; 20];
    memory.read_bytes(out, &mut got).unwrap();
    assert_eq!(
        got,
        [
            0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb, 0x37,
            0x8c, 0x8e, 0xf1, 0x46, 0xbe, 0x00
        ]
    );
}

#[test]
fn set_end_of_file_ret20_checks_length_and_reports_status() {
    let (mut kernel, mut memory) = setup();
    let file = create_system_file(&mut kernel, &mut memory);
    for (length, status) in [(4097i64, 0), (-1, 0xc000_000d), (7, 0)] {
        memory.write_bytes(VOLUME, &length.to_le_bytes()).unwrap();
        let sp = frame(
            &mut kernel,
            &mut memory,
            226,
            &[file, FILE_STATUS, VOLUME, 8, 20],
        );
        kernel.dispatch(226, &mut memory).unwrap();
        assert_eq!(kernel.cpu.regs[ESP], sp);
        assert_eq!(kernel.cpu.regs[EAX], status);
        assert_eq!(memory.read32(FILE_STATUS), Ok(status));
        assert_eq!(memory.read32(FILE_STATUS + 4), Ok(0));
        let info = kernel.file_information(file).unwrap();
        assert_eq!(
            info.end_of_file,
            if status == 0 { length as u64 } else { 4097 }
        );
        assert_eq!(info.position, 0);
    }
}

#[test]
fn kernel_stack_pages_are_reusable_and_thread_objects_avoid_active_stacks() {
    let (mut kernel, mut memory) = setup();
    let before = memory.mapped_bytes();
    let stack = |kernel: &mut Kernel, memory: &mut Memory| {
        frame(kernel, memory, 169, &[16384, 0]);
        kernel.dispatch(169, memory).unwrap();
        kernel.cpu.regs[EAX]
    };
    let top = stack(&mut kernel, &mut memory);
    assert_eq!(memory.mapped_bytes(), before + 16384);
    memory.write32(top - 4, 0x1234).unwrap();
    let id = create(&mut kernel, &mut memory, false, 0, 0);
    assert!(kernel.thread_info(id).unwrap().object >= top);
    assert_eq!(memory.read32(top - 4), Ok(0x1234));
    let active = memory.mapped_bytes();
    frame(&mut kernel, &mut memory, 170, &[top, top - 16384]);
    kernel.dispatch(170, &mut memory).unwrap();
    assert_eq!(memory.mapped_bytes(), active - 16384);
    assert!(memory.read32(top - 4).is_err());
    assert_eq!(stack(&mut kernel, &mut memory), top);
    assert_eq!(memory.read32(top - 4), Ok(0));
}
