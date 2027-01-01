use xbox::kernel::{KernelError, ThreadState};
use xbox::machine::{Machine, StopReason};

mod common;
use common::{ENTRY, executable};

#[test]
fn returning_from_bootstrap_finishes_its_thread() {
    let mut machine = Machine::load_xbe(&executable(&[0xc3], &[])).unwrap();
    assert!(matches!(machine.run(20), StopReason::Finished));
    assert_eq!(machine.steps, 2);
    assert_eq!(machine.kernel.live_threads(), 0);
    assert_eq!(
        machine.kernel.thread_info(4).unwrap().state,
        ThreadState::Terminated
    );
    assert!(matches!(machine.run(20), StopReason::Finished));
}

#[test]
fn unknown_import_does_not_return_success_or_advance_the_guest_stack() {
    let mut code = vec![0xb8];
    code.extend_from_slice(&0x800001ffu32.to_le_bytes());
    code.extend_from_slice(&[0xff, 0xd0]);
    let mut machine = Machine::load_xbe(&executable(&code, &[511])).unwrap();
    machine.step().unwrap();
    machine.step().unwrap();
    let before = machine.kernel.cpu;
    assert!(matches!(
        machine.step(),
        Err(StopReason::Kernel(KernelError::UnsupportedOrdinal(511)))
    ));
    assert_eq!(machine.kernel.cpu, before);
    assert_eq!(machine.kernel_calls.get(&511), Some(&1));
}

#[test]
fn work_budget_is_bounded_across_scheduler_quanta() {
    let mut machine = Machine::load_xbe(&executable(&[0xeb, 0xfe], &[])).unwrap();
    assert!(matches!(machine.run(1200), StopReason::BudgetExhausted));
    assert_eq!(machine.steps, 1200);
    assert_eq!(machine.kernel.cpu.eip, ENTRY);
    assert_eq!(machine.kernel.current_thread_id(), Some(4));
}

#[test]
fn guest_xbe_creates_a_thread_which_runs_its_own_system_and_start_routines() {
    let mut code = vec![];
    fn push(code: &mut Vec<u8>, value: u32) {
        code.push(0x68);
        code.extend_from_slice(&value.to_le_bytes());
    }
    for value in [
        ENTRY + 0x50,
        0,
        0,
        0x12345678,
        ENTRY + 0x68,
        0,
        0,
        0x4000,
        0,
        ENTRY + 0xc0,
    ] {
        push(&mut code, value);
    }
    code.push(0xb8);
    code.extend_from_slice(&0x800000ffu32.to_le_bytes());
    code.extend_from_slice(&[0xff, 0xd0, 0xc3]);
    code.resize(0x50, 0x90);
    // SystemRoutine(StartRoutine, Context): call the actual guest StartRoutine.
    code.extend_from_slice(&[0xff, 0x74, 0x24, 8, 0xff, 0x54, 0x24, 8, 0xc2, 8, 0]);
    code.resize(0x68, 0x90);
    code.extend_from_slice(&[0x8b, 0x44, 0x24, 4, 0xa3]);
    code.extend_from_slice(&(ENTRY + 0xc4).to_le_bytes());
    code.extend_from_slice(&[0xc2, 4, 0]);
    let mut machine = Machine::load_xbe(&executable(&code, &[255])).unwrap();
    assert!(matches!(machine.run(2000), StopReason::Finished));
    assert_eq!(machine.kernel.thread_count(), 2);
    assert_eq!(machine.kernel.live_threads(), 0);
    assert_eq!(machine.memory.read32(ENTRY + 0xc4), Ok(0x12345678));
    assert!(machine.memory.read32(ENTRY + 0xc0).unwrap() != 0);
    assert_eq!(machine.kernel_calls.get(&255), Some(&1));
}

fn machine_with_ready_child() -> Machine {
    let mut code = vec![0x90; 0x40];
    code[..2].copy_from_slice(&[0xeb, 0xfe]);
    code[0x20..0x22].copy_from_slice(&[0xeb, 0xfe]);
    let mut machine = Machine::load_xbe(&executable(&code, &[255])).unwrap();
    let frame = machine.kernel.cpu.regs[4] - 44;
    machine.memory.write32(frame, ENTRY).unwrap();
    for (index, value) in [
        ENTRY + 0xc0,
        0,
        0x4000,
        0,
        0,
        ENTRY + 0x20,
        0,
        0,
        0,
        ENTRY + 0x20,
    ]
    .into_iter()
    .enumerate()
    {
        machine
            .memory
            .write32(frame + 4 + index as u32 * 4, value)
            .unwrap();
    }
    machine.kernel.cpu.regs[4] = frame;
    machine.kernel.dispatch(255, &mut machine.memory).unwrap();
    assert_eq!(machine.kernel.thread_count(), 2);
    machine
}

#[test]
fn quantum_is_deferred_until_interrupts_are_enabled() {
    let mut machine = machine_with_ready_child();
    machine.kernel.cpu.eflags &= !xbox::cpu::IF;
    assert!(matches!(machine.run(700), StopReason::BudgetExhausted));
    assert_eq!(machine.kernel.current_thread_id(), Some(4));
    machine.kernel.cpu.eflags |= xbox::cpu::IF;
    machine.step().unwrap();
    assert_eq!(machine.kernel.current_thread_id(), Some(8));
}

#[test]
fn quantum_is_deferred_at_dispatch_level() {
    let mut machine = machine_with_ready_child();
    machine
        .memory
        .write8(xbox::kernel::KPCR_ADDRESS + 0x24, 2)
        .unwrap();
    assert!(matches!(machine.run(700), StopReason::BudgetExhausted));
    assert_eq!(machine.kernel.current_thread_id(), Some(4));
    machine
        .memory
        .write8(xbox::kernel::KPCR_ADDRESS + 0x24, 0)
        .unwrap();
    machine.step().unwrap();
    assert_eq!(machine.kernel.current_thread_id(), Some(8));
}

fn machine_with_guest_timer() -> Machine {
    use xbox::exports::HardwareProfile;
    let mut code = Vec::new();
    fn call(code: &mut Vec<u8>, thunk: u32, reversed_args: &[u32]) {
        for value in reversed_args {
            code.push(0x68);
            code.extend_from_slice(&value.to_le_bytes());
        }
        code.extend_from_slice(&[0xff, 0x15]);
        code.extend_from_slice(&thunk.to_le_bytes());
    }
    call(&mut code, ENTRY + 0x80, &[0x12345678, ENTRY + 0x60, 0x2040]);
    call(&mut code, ENTRY + 0x84, &[0, 0x2000]);
    // KeSetTimer(Timer, LARGE_INTEGER(-10ms), Dpc), 16 stack bytes.
    call(
        &mut code,
        ENTRY + 0x88,
        &[0x2040, u32::MAX, (-100000_i32) as u32, 0x2000],
    );
    code.extend_from_slice(&[0xf4, 0x90, 0x90, 0x90, 0xf4]);
    code.resize(0x60, 0x90);
    // The DPC routine: store a marker, return stdcall with four arguments.
    code.extend_from_slice(&[0xc7, 0x05]);
    code.extend_from_slice(&0x2080_u32.to_le_bytes());
    code.extend_from_slice(&0xfeedface_u32.to_le_bytes());
    code.extend_from_slice(&[0xc2, 16, 0]);
    let mut profile = HardwareProfile::emulated_retail();
    profile.initial_tick_count = u32::MAX - 3;
    let mut machine =
        Machine::load_xbe_with_profile(&executable(&code, &[107, 113, 149, 156]), profile).unwrap();
    machine.memory.map_zeroed(0x2000, 4096).unwrap();
    assert!(matches!(machine.run(100), StopReason::Halted));
    assert_eq!(machine.kernel.cpu.regs[0], 0); // Timer was not previously inserted.
    assert_eq!(machine.kernel.timer_count(), 1);
    machine
}

#[test]
fn explicit_clocks_expire_guest_timer_and_its_dpc_runs_once_if_and_irql_allow() {
    use xbox::cpu::IF;
    use xbox::kernel::KPCR_ADDRESS;
    use xbox::timers::Clocks;
    let mut machine = machine_with_guest_timer();
    let tick = machine.exports.address(156).unwrap();
    assert_eq!(machine.kernel.clocks().interrupt_100ns, 0);
    assert_eq!(machine.memory.read32(tick), Ok(u32::MAX - 3));
    let before = machine
        .advance_time(Clocks {
            interrupt_100ns: 99999,
            system_100ns: 0x100000005,
        })
        .unwrap();
    assert!(before.expired.is_empty());
    assert_eq!(machine.memory.read32(tick), Ok(5));
    assert_eq!(machine.memory.read32(0x2004), Ok(0));
    let expired = machine
        .advance_time(Clocks {
            interrupt_100ns: 100000,
            system_100ns: 0x200000006,
        })
        .unwrap();
    assert_eq!(expired.expired, [0x2000]);
    assert_eq!(expired.queued_dpcs, 1);
    assert_eq!(machine.memory.read32(tick), Ok(6));
    assert_eq!(machine.memory.read32(0x2004), Ok(1));
    assert_eq!(machine.memory.read8(0x2003), Ok(0));
    let pending = machine.kernel.pending_dpcs(&machine.memory).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].routine, ENTRY + 0x60);
    assert_eq!(pending[0].context, 0x12345678);
    assert_eq!((pending[0].argument1, pending[0].argument2), (6, 2));
    machine.kernel.cpu.eflags &= !IF;
    machine.step().unwrap(); // Deferred while CLI is in effect.
    machine.kernel.cpu.eflags |= IF;
    machine.memory.write8(KPCR_ADDRESS + 0x24, 2).unwrap();
    machine.step().unwrap(); // Deferred at DISPATCH_LEVEL.
    machine.memory.write8(KPCR_ADDRESS + 0x24, 0).unwrap();
    let cpu = machine.kernel.cpu;
    // Delivered now: the routine stores its marker on the DPC stack, returns
    // with ret 16, and the interrupted context comes back unchanged.
    machine.step().unwrap();
    assert!(machine.kernel.in_dpc());
    assert_eq!(machine.memory.read32(0x2080), Ok(0xfeed_face));
    assert_eq!(machine.memory.read8(KPCR_ADDRESS + 0x24), Ok(2));
    assert_eq!(machine.memory.read8(0x2042), Ok(0));
    machine.step().unwrap();
    machine.step().unwrap();
    assert!(!machine.kernel.in_dpc());
    assert!(!machine.kernel.has_pending_dpcs());
    assert_eq!(machine.kernel.cpu, cpu);
    assert_eq!(machine.memory.read8(KPCR_ADDRESS + 0x24), Ok(0));
}

#[test]
fn rejected_clock_reversal_leaves_tick_and_guest_timer_state_unchanged() {
    use xbox::timers::Clocks;
    let mut machine = machine_with_guest_timer();
    let clocks = Clocks {
        interrupt_100ns: 20000,
        system_100ns: 30000,
    };
    machine.advance_time(clocks).unwrap();
    let mut before = [0; 128];
    machine.memory.read_bytes(0x2000, &mut before).unwrap();
    let tick = machine.exports.address(156).unwrap();
    let tick_before = machine.memory.read32(tick);
    assert!(
        machine
            .advance_time(Clocks {
                interrupt_100ns: 19999,
                system_100ns: 40000
            })
            .is_err()
    );
    let mut after = [0; 128];
    machine.memory.read_bytes(0x2000, &mut after).unwrap();
    assert_eq!(before, after);
    assert_eq!(machine.kernel.clocks(), clocks);
    assert_eq!(machine.memory.read32(tick), tick_before);
}

#[test]
fn guest_reads_explicit_boot_identity_and_writes_launch_data_pointer_as_data() {
    use xbox::exports::{BootProfile, HardwareProfile};
    let boot = BootProfile::native(b"\\Device\\Harddisk0\\partition1\\start.xbe").unwrap();
    let path_length = boot.image_path.len() as u32;
    let mut code = Vec::new();
    let load = |code: &mut Vec<u8>, address: u32| {
        code.push(0xa1);
        code.extend_from_slice(&address.to_le_bytes());
    };
    let store = |code: &mut Vec<u8>, address: u32| {
        code.push(0xa3);
        code.extend_from_slice(&address.to_le_bytes());
    };
    load(&mut code, ENTRY + 0x80); // IAT164 -> address of pointer variable.
    code.extend_from_slice(&[0x8b, 0x00]); // Read the cold-boot NULL value.
    store(&mut code, 0x2000);
    load(&mut code, ENTRY + 0x80);
    code.extend_from_slice(&[0xc7, 0x00]);
    code.extend_from_slice(&0x2040_u32.to_le_bytes()); // Guest updates variable.
    load(&mut code, ENTRY + 0x84); // IAT326 -> STRING descriptor, not STRING*.
    code.extend_from_slice(&[0x0f, 0xb7, 0x10, 0x89, 0x15]);
    code.extend_from_slice(&0x2004_u32.to_le_bytes()); // DWORD length from EDX.
    code.extend_from_slice(&[0x8b, 0x40, 0x04, 0x0f, 0xb6, 0x00]);
    store(&mut code, 0x2008);
    code.push(0xf4);
    let mut machine = Machine::load_xbe_with_boot(
        &executable(&code, &[164, 326]),
        HardwareProfile::emulated_retail(),
        boot,
    )
    .unwrap();
    machine.memory.map_zeroed(0x2000, 4096).unwrap();
    assert!(matches!(machine.run(100), StopReason::Halted));
    assert_eq!(machine.memory.read32(0x2000), Ok(0));
    assert_eq!(machine.memory.read32(0x2004), Ok(path_length));
    assert_eq!(machine.memory.read32(0x2008), Ok(u32::from(b'\\')));
    assert_eq!(
        machine.memory.read32(machine.exports.address(164).unwrap()),
        Ok(0x2040)
    );
    assert!(machine.exports.function_imports.is_empty());
    assert!(machine.kernel_calls.is_empty());
}

#[test]
fn runtime_keeps_demand_section_unmapped_until_guest_load_and_frees_final_reference() {
    const HEADER: u32 = common::BASE + 0x238;
    const DATA: u32 = 0x20000;
    const ORIGINAL: u32 = 0x12345678;
    const DIRTY: u32 = 0xcafebabe;
    fn service(code: &mut Vec<u8>, ordinal: u32) {
        code.push(0x68);
        code.extend_from_slice(&HEADER.to_le_bytes());
        code.push(0xb8);
        code.extend_from_slice(&(0x80000000 | ordinal).to_le_bytes());
        code.extend_from_slice(&[0xff, 0xd0]);
    }
    fn copy_to_output(code: &mut Vec<u8>, source: u32, output: u32) {
        code.push(0xa1);
        code.extend_from_slice(&source.to_le_bytes());
        code.push(0xa3);
        code.extend_from_slice(&output.to_le_bytes());
    }
    let mut code = Vec::new();
    service(&mut code, 327);
    copy_to_output(&mut code, DATA, 0x3000);
    code.extend_from_slice(&[0xc7, 0x05]);
    code.extend_from_slice(&(DATA + 4).to_le_bytes());
    code.extend_from_slice(&DIRTY.to_le_bytes());
    service(&mut code, 327);
    copy_to_output(&mut code, DATA + 4, 0x3004);
    service(&mut code, 328);
    copy_to_output(&mut code, DATA + 4, 0x3008);
    service(&mut code, 328);
    code.push(0xf4);
    assert!(code.len() < 0x80);
    let mut bytes = executable(&code, &[327, 328]);
    fn put(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    put(&mut bytes, 0x10c, 0x11000);
    put(&mut bytes, 0x11c, 2);
    for (offset, value) in [
        (0, 1), // Writable, not PRELOAD.
        (4, DATA),
        (8, 4096),
        (12, 0x1100),
        (16, 8),
        (20, common::BASE + 0x310),
        (28, common::BASE + 0x402),
        (32, common::BASE + 0x402),
    ] {
        put(&mut bytes, 0x238 + offset, value);
    }
    bytes[0x310..0x317].copy_from_slice(b"DEMAND\0");
    bytes.extend_from_slice(&ORIGINAL.to_le_bytes());
    bytes.extend_from_slice(&0xaabbccdd_u32.to_le_bytes());
    let mut machine = Machine::load_xbe(&bytes).unwrap();
    assert!(machine.memory.is_image_reserved(DATA));
    assert!(machine.memory.read32(DATA).is_err());
    let mut allocator = xbox::vmm::Vmm::new();
    assert!(
        allocator
            .allocate(
                &mut machine.memory,
                DATA,
                0,
                4096,
                xbox::vmm::MEM_RESERVE,
                4
            )
            .is_err()
    );
    machine.memory.map_zeroed(0x3000, 4096).unwrap();
    assert!(matches!(machine.run(100), StopReason::Halted));
    assert_eq!(machine.memory.read32(0x3000), Ok(ORIGINAL));
    assert_eq!(machine.memory.read32(0x3004), Ok(DIRTY));
    assert_eq!(machine.memory.read32(0x3008), Ok(DIRTY));
    assert!(machine.memory.read32(DATA).is_err());
    assert!(machine.memory.is_image_reserved(DATA));
    assert_eq!(machine.memory.read32(HEADER + 24), Ok(0));
    assert_eq!(machine.memory.read16(common::BASE + 0x402), Ok(0));
    assert_eq!(machine.kernel_calls.get(&327), Some(&2));
    assert_eq!(machine.kernel_calls.get(&328), Some(&2));
}

#[test]
fn virtual_time_follows_the_instruction_count_at_733_mhz() {
    let mut machine = Machine::load_xbe(&executable(&[0xeb, 0xfe], &[])).unwrap();
    assert!(matches!(machine.run(4999), StopReason::BudgetExhausted));
    // Published once per 500-step quantum.
    assert_eq!(machine.kernel.clocks().interrupt_100ns, 4500 * 3 / 220);
    assert!(matches!(machine.run(1), StopReason::BudgetExhausted));
    assert_eq!(machine.tsc, 5000);
    // 5000 instructions are 6.82 us: 68 units of 100 ns.
    assert_eq!(machine.kernel.clocks().interrupt_100ns, 68);
    assert_eq!(machine.virtual_clocks().system_100ns, 68);
}

#[test]
fn a_guest_that_spins_without_changing_anything_is_taken_on_to_the_next_timer() {
    use xbox::exports::HardwareProfile;
    let mut code = Vec::new();
    fn call(code: &mut Vec<u8>, thunk: u32, reversed_args: &[u32]) {
        for value in reversed_args {
            code.push(0x68);
            code.extend_from_slice(&value.to_le_bytes());
        }
        code.extend_from_slice(&[0xff, 0x15]);
        code.extend_from_slice(&thunk.to_le_bytes());
    }
    call(&mut code, ENTRY + 0x80, &[0x12345678, ENTRY + 0x60, 0x2040]);
    call(&mut code, ENTRY + 0x84, &[0, 0x2000]);
    // KeSetTimer for 10 ms, then wait: a register-only loop that never writes.
    call(&mut code, ENTRY + 0x88, &[0x2040, u32::MAX, (-100000_i32) as u32, 0x2000]);
    code.extend_from_slice(&[0x40, 0x48, 0xeb, 0xfc]);
    code.resize(0x60, 0x90);
    // The DPC routine stores a marker and returns.
    code.extend_from_slice(&[0xc7, 0x05]);
    code.extend_from_slice(&0x2080_u32.to_le_bytes());
    code.extend_from_slice(&0xfeedface_u32.to_le_bytes());
    code.extend_from_slice(&[0xc2, 16, 0]);
    let mut machine = Machine::load_xbe_with_profile(
        &executable(&code, &[107, 113, 149, 156]),
        HardwareProfile::emulated_retail(),
    )
    .unwrap();
    machine.memory.map_zeroed(0x2000, 4096).unwrap();
    // 20,000 steps are 27 us of the console's time; the timer is 10 ms away. Without skipping the
    // marker could not be there.
    assert!(matches!(machine.run(20_000), StopReason::BudgetExhausted));
    assert!(machine.spin_skips >= 1, "the loop was not recognised");
    assert_eq!(machine.memory.read32(0x2080), Ok(0xfeed_face));
    assert!(machine.kernel.clocks().interrupt_100ns >= 100_000);
}

#[test]
fn a_loop_that_counts_is_not_a_spin() {
    // inc eax; jmp: the registers change at every visit, so no skip however long it runs.
    let mut machine = Machine::load_xbe(&executable(&[0x40, 0xeb, 0xfd], &[])).unwrap();
    assert!(matches!(machine.run(20_000), StopReason::BudgetExhausted));
    assert_eq!(machine.spin_skips, 0);
}

#[test]
fn quick_resume_counts_guest_stores_the_same_with_a_cold_tlb() {
    // Store AX or EAX to a user page. Its cached translation is deliberately
    // absent after loading a snapshot, but the spin detector sees one write.
    for store in [&[0x66, 0xa3, 0, 0x20, 0, 0][..], &[0xa3, 0, 0x20, 0, 0]] {
        let xbe = executable(store, &[]);
        let mut machine = Machine::load_xbe(&xbe).unwrap();
        machine.memory.map_zeroed(0x2000, 4096).unwrap();
        assert_eq!(machine.memory.read32(0x2000), Ok(0));
        let mut resumed = Machine::load_xbe(&xbe).unwrap();
        resumed.load_state(&machine.save_state()).unwrap();

        for guest in [&mut machine, &mut resumed] {
            let before = guest.memory.guest_writes();
            guest.step().unwrap();
            assert_eq!(guest.memory.guest_writes() - before, 1);
        }
        assert!(resumed.save_state() == machine.save_state());
    }
}

#[test]
fn quick_resume_preserves_thread_scheduling_and_rejects_bad_snapshots_atomically() {
    let mut machine = machine_with_ready_child();
    assert!(matches!(machine.run(348), StopReason::BudgetExhausted));
    let state = machine.save_state();
    assert!(!state.is_empty());
    assert!(matches!(machine.run(1220), StopReason::BudgetExhausted));
    let mut resumed = machine_with_ready_child();
    resumed.load_state(&state).unwrap();
    assert!(matches!(resumed.run(1220), StopReason::BudgetExhausted));
    assert!(resumed.save_state() == machine.save_state());

    let mut corrupt = state.clone();
    corrupt[100] ^= 0x80;
    assert!(resumed.load_state(&corrupt).is_err());
    assert!(resumed.load_state(&state[..state.len() - 3]).is_err());
    assert!(resumed.save_state() == machine.save_state());

    // A valid envelope with an invalid scanout must fail before changing
    // either the guest or the picture displayed by its frontend.
    let mut invalid = machine_with_ready_child();
    invalid.kernel.display = Some(xbox::kernel::DisplayMode {
        mode: 0x0802021a,
        width: 720,
        height: 480,
        format: 0x11,
        bytes_per_pixel: 2,
        pitch: u32::MAX,
        frame_buffer: 0,
    });
    assert!(resumed.load_state(&invalid.save_state()).is_err());
    assert!(resumed.save_state() == machine.save_state());

    // Identical XBE layout and imports, but a different program byte.
    let mut code = vec![0x90; 0x40];
    code[0] = 0xf4;
    let mut other = Machine::load_xbe(&executable(&code, &[255])).unwrap();
    assert_eq!(machine.executable, other.executable);
    assert!(other.load_state(&state).is_err());
    assert_eq!(other.steps, 0);
}

#[test]
fn quick_resume_restores_a_guest_timer_before_the_dpc_fires() {
    let mut machine = machine_with_guest_timer();
    let state = machine.save_state();
    let clocks = xbox::timers::Clocks { interrupt_100ns: 100000, system_100ns: 100000 };
    let expired = machine.advance_time(clocks).unwrap();
    assert_eq!(expired.expired, [0x2000]);
    machine.load_state(&state).unwrap();
    assert_eq!(machine.kernel.timer_count(), 1);
    assert_eq!(machine.advance_time(clocks).unwrap().expired, [0x2000]);
}
