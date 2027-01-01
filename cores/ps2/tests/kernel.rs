use ps2::{
    Cpu, Executable, Memory,
    elf::LoadedSegment,
    kernel::{Kernel, KernelError},
};

fn executable() -> Executable {
    Executable {
        entry: 0x0010_0000,
        flags: 0,
        gp: Some(0x0010_7000),
        segments: vec![LoadedSegment {
            address: 0x0010_0000,
            file_size: 0x100,
            memory_size: 0x1000,
            flags: 7,
        }],
    }
}

fn boot(args: &[u8]) -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(0);
    let mut memory = Memory::new();
    memory.load(0x0010_0000, &[0xa5; 0x100]).unwrap();
    let kernel = Kernel::boot(&mut cpu, &mut memory, &executable(), args).unwrap();
    (kernel, cpu, memory)
}

fn call(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    number: i32,
    arguments: &[u32],
) -> Result<(), KernelError> {
    cpu.r[3] = number as i64 as u64 as u128;
    for (index, &argument) in arguments.iter().enumerate() {
        cpu.r[4 + index] = u128::from(argument);
    }
    kernel.invoke(cpu, memory)
}

fn initialize(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory) {
    call(
        kernel,
        cpu,
        memory,
        0x3c,
        &[0x0010_7000, u32::MAX, 0x10000, 0x0010_0800, 0],
    )
    .unwrap();
    cpu.r[29] = cpu.r[2]; // crt0 performs this after SetupThread.
}

fn create_thread(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    priority: u32,
    stack: u32,
) -> u32 {
    let mut words = Vec::new();
    for value in [
        0u32,
        0x0010_0040,
        stack,
        0x1000,
        0x0010_7700,
        priority,
        0,
        0,
        0,
    ] {
        words.extend_from_slice(&value.to_le_bytes());
    }
    memory.load(0x2000, &words).unwrap();
    // Full translation requires a mapped kernel alias for this host fixture.
    let descriptor = if cpu.system_mode() {
        0x8000_2000
    } else {
        0x2000
    };
    call(kernel, cpu, memory, 0x20, &[descriptor]).unwrap();
    cpu.r[2] as u32
}

fn create_semaphore(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    initial: u32,
    maximum: u32,
) -> u32 {
    let mut bytes = Vec::new();
    // count is an output field; init_count at offset8 is the input.
    for value in [99u32, maximum, initial, 0, 0, 0x12345678] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    memory.load(0x3000, &bytes).unwrap();
    call(kernel, cpu, memory, 0x40, &[0x3000]).unwrap();
    cpu.r[2] as u32
}

#[test]
fn boot_and_setup_thread_supply_real_argv_and_reserve_the_kernel_stack_frame() {
    let (mut kernel, mut cpu, mut memory) = boot(b"cdrom0:TEST.ELF;1\0hello\0");
    assert_eq!(cpu.pc, executable().entry);
    assert_eq!(cpu.r[28], 0x0010_7000);
    let boot_args = cpu.r[4] as u32;
    assert_eq!(memory.read_u32(boot_args).unwrap(), 0);
    assert_eq!(memory.read_u32(boot_args + 4).unwrap(), 2);
    let arg0 = memory.read_u32(boot_args + 8).unwrap();
    assert_eq!(memory.read(arg0, 18).unwrap(), b"cdrom0:TEST.ELF;1\0");
    initialize(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.r[2] as u32, 0x01ff_f000 - 0x2a0);
    assert_eq!(memory.read_u32(0x0010_0800).unwrap(), 2);
    let hello = memory.read_u32(0x0010_0808).unwrap();
    assert_eq!(memory.read(hello, 6).unwrap(), b"hello\0");
    assert_eq!(memory.read_u32(0x0010_080c).unwrap(), 0);
    assert_eq!(memory.read(0x0010_0000, 0x100).unwrap(), &[0xa5; 0x100]);
    call(&mut kernel, &mut cpu, &mut memory, 0x2f, &[]).unwrap();
    assert_eq!(cpu.r[2], 1);
}

#[test]
fn set_gs_crt_programs_analog_mode_registers_and_rejects_other_modes_atomically() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    memory.gs.write_hw(0x10, 1 << 25).unwrap(); // YCrCb selection belongs to OSD.
    cpu.r[2] = 0x1234;
    call(&mut kernel, &mut cpu, &mut memory, 2, &[1, 3, 1]).unwrap();
    let pal = memory.gs.read_hw(0x10).unwrap();
    assert_eq!((pal >> 13) & 3, 3);
    assert_eq!(pal & (1 << 25), 1 << 25);
    assert_eq!(pal & ((1 << 16) | (1 << 17)), 0);
    assert_eq!(memory.gs.read_hw(0x20).unwrap(), 3);
    assert_eq!(cpu.r[2], 0x1234);
    call(&mut kernel, &mut cpu, &mut memory, 2, &[0, 2, 0]).unwrap();
    assert_eq!((memory.gs.read_hw(0x10).unwrap() >> 13) & 3, 2);
    assert_eq!(memory.gs.read_hw(0x20).unwrap(), 0);
    let previous = memory.gs.read_hw(0x10).unwrap();
    assert!(matches!(
        call(&mut kernel, &mut cpu, &mut memory, 2, &[0, 0x50, 0]),
        Err(KernelError::Unsupported { number: 2, .. })
    ));
    assert_eq!(memory.gs.read_hw(0x10).unwrap(), previous);
    assert_eq!(memory.gs.read_hw(0x20).unwrap(), 0);
    assert_eq!(cpu.r[2], 0x1234);
}

#[test]
fn gs_interrupt_mask_services_read_hardware_and_unmask_real_pending_events() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    memory.gs.hblank();
    assert!(!memory.gs.interrupt_pending());
    cpu.r[2] = 0xdead_beefu128 << 64;
    call(&mut kernel, &mut cpu, &mut memory, 0x70, &[]).unwrap();
    assert_eq!(cpu.r[2], (0xdead_beefu128 << 64) | 0x7f00);
    let previous = cpu.r[2];
    call(&mut kernel, &mut cpu, &mut memory, -0x71, &[0]).unwrap();
    assert_eq!(cpu.r[2], previous);
    assert_eq!(memory.gs.read_hw(0x1010).unwrap(), 0x6000); // Mandatory reserved bits.
    assert!(memory.gs.interrupt_pending());
    assert_eq!(memory.hardware.intc_stat & 1, 1);
    call(&mut kernel, &mut cpu, &mut memory, -0x70, &[]).unwrap();
    assert_eq!(cpu.r[2], (0xdead_beefu128 << 64) | 0x6000);
    call(&mut kernel, &mut cpu, &mut memory, 0x71, &[0xffff_ff00]).unwrap();
    assert_eq!(memory.gs.read_hw(0x1010).unwrap(), 0x7f00);
    assert!(!memory.gs.interrupt_pending());
    // Masking GS does not acknowledge the independent INTC latch.
    assert_eq!(memory.hardware.intc_stat & 1, 1);
}

#[test]
fn gs_intc_latch_acknowledgment_remains_cleared_across_advance_cycles() {
    let (_kernel, _cpu, mut memory) = boot(b"");
    memory.gs.write_hw(0x1010, 0).unwrap();
    memory.gs.vblank_field(false);
    assert!(memory.gs.interrupt_pending());
    memory.advance(1);
    assert_eq!(memory.hardware.intc_stat & 1, 1);
    memory.write_u32(0x1000_f000, 1).unwrap();
    assert_eq!(memory.hardware.intc_stat & 1, 0);
    for _ in 0..100 {
        memory.advance(1);
    }
    assert_eq!(memory.hardware.intc_stat & 1, 0);
    memory.gs.hblank();
    memory.advance(1);
    assert_eq!(memory.hardware.intc_stat & 1, 1);
}

#[test]
fn poll_interrupt_records_interrupted_pc_in_cop0_epc() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    cpu.pc = 0x0012_3458;
    cpu.next_pc = 0x0012_345c;
    cpu.cop0.r[12] = (cpu.cop0.r[12] | 1 | ps2::cop0::EIE | (1 << 10)) & !ps2::cop0::ERL;
    // Add a handler for cause 9 (Timer 0)
    let handler_code = 0x0010_0000;
    memory.write_u32(handler_code, 0x03e0_0008).unwrap(); // jr ra
    memory.write_u32(handler_code + 4, 0).unwrap();        // nop
    cpu.r[4] = 9;
    cpu.r[5] = handler_code as u128;
    cpu.r[6] = 0;
    cpu.r[7] = 0;
    call(&mut kernel, &mut cpu, &mut memory, 0x10, &[9, handler_code, 0, 0]).unwrap();

    cpu.pc = 0x0012_3458;
    cpu.next_pc = 0x0012_345c;
    cpu.cop0.r[12] = (cpu.cop0.r[12] | 1 | ps2::cop0::EIE | (1 << 10)) & !ps2::cop0::ERL;
    memory.hardware.intc_mask = 1 << 9;
    memory.hardware.intc_stat = 1 << 9;
    let interrupted = kernel.poll_interrupt(&mut cpu, &mut memory).unwrap();
    assert!(interrupted);
    assert_eq!(cpu.cop0.r[14], 0x0012_3458);
}

#[test]
fn automatic_stack_and_boot_page_avoid_high_ram_executable_allocations() {
    let mut exec = executable();
    exec.segments.push(LoadedSegment {
        address: 0x01ff_0000,
        file_size: 0x1000,
        memory_size: 0x1000,
        flags: 4,
    });
    let mut cpu = Cpu::new(0);
    let mut memory = Memory::new();
    memory.fill(0x01ff_0000, 0x1000, 0x5a).unwrap();
    let mut kernel = Kernel::boot(&mut cpu, &mut memory, &exec, b"").unwrap();
    initialize(&mut kernel, &mut cpu, &mut memory);
    assert!(cpu.r[2] as u32 + 0x2a0 <= 0x01ff_0000);
    assert_eq!(memory.read(0x01ff_0000, 0x1000).unwrap(), &[0x5a; 0x1000]);
}

#[test]
fn explicit_bss_stack_preserves_its_virtual_alias_but_cannot_destroy_file_bytes() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3c,
        &[0, 0x8010_0100, 0x800, 0x100, 0],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, 0x8010_0900 - 0x2a0);
    let previous = cpu.r[2];
    assert!(matches!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x3c,
            &[0, 0x0010_0000, 0x800, 0x100, 0]
        ),
        Err(KernelError::Invalid { .. })
    ));
    assert_eq!(cpu.r[2], previous);
    assert_eq!(memory.read(0x0010_0000, 0x100).unwrap(), &[0xa5; 0x100]);
}

#[test]
fn setup_heap_exposes_real_bounds_without_initializing_overlay_storage() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let stack_base = cpu.r[2] as u32 + 0x2a0 - 0x10000;
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3d,
        &[0x0010_1000, u32::MAX],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, stack_base);
    call(&mut kernel, &mut cpu, &mut memory, 0x3e, &[]).unwrap();
    assert_eq!(cpu.r[2] as u32, stack_base);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3d,
        &[0x2010_1000, 0x2000],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, 0x2010_3000);
    assert!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x3d,
            &[0x01ff_f000, 0x2000]
        )
        .is_err()
    );
    call(&mut kernel, &mut cpu, &mut memory, 0x3e, &[]).unwrap();
    assert_eq!(cpu.r[2] as u32, 0x2010_3000);
    assert!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x3d,
            &[stack_base - 16, 32]
        )
        .is_err()
    );
    call(&mut kernel, &mut cpu, &mut memory, 0x3d, &[0x0010_1000, 0]).unwrap();
    assert_eq!(cpu.r[2] as u32, 0x0010_1000);
}

#[test]
fn priority_switches_preserve_complete_thread_state_and_keep_cop0_global() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    cpu.set_system_mode(true);
    cpu.cop0.tlb[0] = ps2::cop0::TlbEntry {
        entry_hi: 0x0010_0000,
        entry_lo: [(0x100 << 6) | 0x1f, (0x101 << 6) | 0x1f],
        page_mask: 0,
    };
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 16]).unwrap();
    let child = create_thread(&mut kernel, &mut cpu, &mut memory, 8, 0x0020_0000);
    assert_eq!(child, 2);
    cpu.r[16] = 0x112233445566778899aabbccddeeff00;
    cpu.fpu.r[5] = 0xdeadbeef;
    cpu.cop0.r[9] = 111;
    cpu.jump(0x0010_0080);
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[child, 0xabcdef]).unwrap();
    assert_eq!(kernel.current_thread(), child);
    assert_eq!(cpu.pc, 0x0010_0040);
    assert_eq!(cpu.r[4], 0xabcdef);
    assert_eq!(cpu.r[28], 0x0010_7700);
    assert_eq!(cpu.r[29], 0x0020_0fe0);
    assert_eq!(cpu.cop0.r[9], 111);
    assert!(cpu.system_mode());
    cpu.r[16] = 0xfedcba98765432100123456789abcdef;
    cpu.fpu.r[5] = 0xaabbccdd;
    cpu.cop0.r[9] = 222;
    call(&mut kernel, &mut cpu, &mut memory, 0x32, &[]).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.pc, 0x0010_0080);
    assert_eq!(cpu.r[16], 0x112233445566778899aabbccddeeff00);
    assert_eq!(cpu.fpu.r[5], 0xdeadbeef);
    assert_eq!(cpu.cop0.r[9], 222);
    cpu.cop0.r[9] = 333;
    call(&mut kernel, &mut cpu, &mut memory, 0x33, &[child]).unwrap();
    assert_eq!(kernel.current_thread(), child);
    assert_eq!(cpu.r[16], 0xfedcba98765432100123456789abcdef);
    assert_eq!(cpu.fpu.r[5], 0xaabbccdd);
    assert_eq!(cpu.cop0.r[9], 333);
    call(&mut kernel, &mut cpu, &mut memory, 0x23, &[]).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x30,
        &[child, 0x8000_4000],
    )
    .unwrap();
    assert_eq!(memory.read_u32(0x4000).unwrap(), 16);
    call(&mut kernel, &mut cpu, &mut memory, 0x21, &[child]).unwrap();
    assert_eq!(cpu.r[2] as u32, child);
}

#[test]
fn equal_priority_ready_threads_rotate_in_fifo_order() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 16]).unwrap();
    let first = create_thread(&mut kernel, &mut cpu, &mut memory, 16, 0x200000);
    let second = create_thread(&mut kernel, &mut cpu, &mut memory, 16, 0x210000);
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[first, 1]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[second, 2]).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    for expected in [first, second, 1] {
        call(&mut kernel, &mut cpu, &mut memory, 0x2b, &[16]).unwrap();
        assert_eq!(kernel.current_thread(), expected);
    }
}

#[test]
fn semaphore_wait_really_blocks_and_signal_hands_the_token_to_the_waiter() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 16]).unwrap();
    let sema = create_semaphore(&mut kernel, &mut cpu, &mut memory, 0, 1);
    assert_eq!(sema, 0);
    let child = create_thread(&mut kernel, &mut cpu, &mut memory, 8, 0x200000);
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[child, 0]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x44, &[sema]).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    call(&mut kernel, &mut cpu, &mut memory, 0x47, &[sema, 0x4000]).unwrap();
    assert_eq!(memory.read_u32(0x4000).unwrap(), 0);
    assert_eq!(memory.read_u32(0x400c).unwrap(), 1);
    call(&mut kernel, &mut cpu, &mut memory, 0x42, &[sema]).unwrap();
    assert_eq!(kernel.current_thread(), child);
    assert_eq!(cpu.r[2] as u32, sema);
    call(&mut kernel, &mut cpu, &mut memory, 0x23, &[]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x45, &[sema]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1);
    call(&mut kernel, &mut cpu, &mut memory, -0x43, &[sema]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x42, &[sema]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1); // max_count was not exceeded.
    call(&mut kernel, &mut cpu, &mut memory, -0x46, &[sema]).unwrap();
    assert_eq!(cpu.r[2] as u32, sema);
    call(&mut kernel, &mut cpu, &mut memory, 0x45, &[sema]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1);
}

#[test]
fn deleting_a_semaphore_releases_blocked_waiters_with_failure() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 16]).unwrap();
    let sema = create_semaphore(&mut kernel, &mut cpu, &mut memory, 0, 1);
    let child = create_thread(&mut kernel, &mut cpu, &mut memory, 8, 0x200000);
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[child, 0]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x44, &[sema]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x41, &[sema]).unwrap();
    assert_eq!(kernel.current_thread(), child);
    assert_eq!(cpu.r[2] as i32, -1);
}

#[test]
fn a_wait_with_no_runnable_thread_is_an_explicit_deadlock() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let sema = create_semaphore(&mut kernel, &mut cpu, &mut memory, 0, 1);
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x44, &[sema]),
        Err(KernelError::NoRunnableThread)
    );
    assert_eq!(kernel.exit_status(), None);
}

#[test]
fn unsupported_services_keep_machine_state_and_exit_records_the_actual_status() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    let calls = kernel.syscalls();
    cpu.r[2] = 0x12345678901234567890;
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x75, &[1, 2, 3, 4, 5]),
        Err(KernelError::Unsupported {
            number: 0x75,
            args: [1, 2, 3, 4, 5]
        })
    );
    assert_eq!(cpu.r[2], 0x12345678901234567890);
    assert_eq!(kernel.syscalls(), calls);
    call(&mut kernel, &mut cpu, &mut memory, 0x04, &[(-7i32) as u32]).unwrap();
    assert_eq!(kernel.exit_status(), Some(-7));
    assert!(matches!(
        call(&mut kernel, &mut cpu, &mut memory, 0x2f, &[]),
        Err(KernelError::Exited { status: -7 })
    ));
}

#[test]
fn cache_flush_has_coherent_memory_semantics_and_checks_its_operation() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    memory.write_u32(0x6000, 0x12345678).unwrap();
    for mode in 0..4 {
        call(&mut kernel, &mut cpu, &mut memory, 0x64, &[mode]).unwrap();
    }
    call(&mut kernel, &mut cpu, &mut memory, -0x68, &[0]).unwrap();
    assert_eq!(kernel.cache_flushes(), 5);
    assert_eq!(memory.read_u32(0x6000).unwrap(), 0x12345678);
    assert!(matches!(
        call(&mut kernel, &mut cpu, &mut memory, 0x64, &[4]),
        Err(KernelError::Invalid { .. })
    ));
    assert_eq!(kernel.cache_flushes(), 5);
}

#[test]
fn boot_rejects_oversized_arguments_or_no_free_ram_before_writing_anything() {
    let mut cpu = Cpu::new(0x2000);
    let mut memory = Memory::new();
    let saved = cpu.clone();
    assert!(Kernel::boot(&mut cpu, &mut memory, &executable(), &[b'x'; 257]).is_err());
    assert_eq!(cpu, saved);
    assert_eq!(memory.read_u32(0x01fff000).unwrap(), 0);
    let mut exec = executable();
    exec.segments[0] = LoadedSegment {
        address: 0,
        file_size: 4,
        memory_size: 32 * 1024 * 1024,
        flags: 7,
    };
    assert!(Kernel::boot(&mut cpu, &mut memory, &exec, b"").is_err());
    assert_eq!(cpu, saved);
}

#[test]
fn retail_stacks_may_end_at_ram_top_or_supply_an_explicit_top_with_zero_size() {
    let (mut kernel, mut cpu, mut memory) = boot(b"test");
    assert!((cpu.r[4] as u32) < 0x0010_0000);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3c,
        &[0, 0x01ff_0000, 0x10000, 0x100, 0],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, 0x0200_0000 - 0x2a0);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3c,
        &[0, 0x008f_f800, 0, 0x100, 0],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, 0x008f_f560);
}

#[test]
fn heap_can_be_above_an_explicit_low_stack_and_reuse_elf_overlay_storage() {
    let mut exec = executable();
    exec.entry = 0x0020_0000;
    exec.segments[0].address = 0x0020_0000;
    let mut cpu = Cpu::new(0);
    let mut memory = Memory::new();
    memory.fill(0x0020_0000, 0x1000, 0x5a).unwrap();
    let mut kernel = Kernel::boot(&mut cpu, &mut memory, &exec, b"").unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3c,
        &[0, 0x0010_0000, 0xe8000, 0x100, 0],
    )
    .unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3d,
        &[0x004e_8600, 0x10000],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, 0x004f_8600);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x3d,
        &[0x0020_0000, 0x1000],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as u32, 0x0020_1000);
    assert_eq!(memory.read(0x0020_0000, 0x1000).unwrap(), &[0x5a; 0x1000]);
}

#[test]
fn custom_syscall_executes_guest_handler_and_restores_return_address_stack_and_pc() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    // addiu v0,a0,7; jr ra; nop
    let mut handler = Vec::new();
    for word in [0x2482_0007u32, 0x03e0_0008, 0] {
        handler.extend_from_slice(&word.to_le_bytes());
    }
    memory.load(0x0030_0000, &handler).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x74,
        &[0x83, 0x0030_0000],
    )
    .unwrap();
    let stack = cpu.r[29];
    cpu.r[31] = 0x0010_0080;
    cpu.jump(0x0010_00c0);
    call(&mut kernel, &mut cpu, &mut memory, 0x83, &[35]).unwrap();
    assert_eq!(cpu.pc, 0x0030_0000);
    for _ in 0..8 {
        cpu.step(&mut memory).unwrap();
    }
    assert_eq!(cpu.pc, 0x0010_00c0);
    assert_eq!(cpu.r[2], 42);
    assert_eq!(cpu.r[29], stack);
    assert_eq!(cpu.r[31], 0x0010_0080);
    call(&mut kernel, &mut cpu, &mut memory, 0x74, &[0x83, 0]).unwrap();
    assert!(matches!(
        call(&mut kernel, &mut cpu, &mut memory, 0x83, &[]),
        Err(KernelError::Unsupported { number: 0x83, .. })
    ));
}

fn execute_callback(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, resume: u32) {
    for _ in 0..64 {
        if let ps2::StepOutcome::Syscall { .. } = cpu.step(memory).unwrap() {
            kernel.invoke(cpu, memory).unwrap();
        }
        if cpu.pc == resume {
            return;
        }
    }
    panic!("interrupt callback did not return to the interrupted PC");
}

#[test]
fn sdk_syscall_table_lookup_returns_callable_kseg_handlers_and_restores_overrides() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let table = (memory.read_u32(0x8000_02f0).unwrap() << 16)
        | (memory.read_u32(0x8000_02f8).unwrap() & 0xffff);
    assert!((0x8000_0000..0x8200_0000).contains(&table));
    let builtin = memory.read_u32(table + 0x7f * 4).unwrap();
    assert!((0x8000_0000..0x8200_0000).contains(&builtin));
    assert_eq!(memory.read_u32(builtin).unwrap(), 0x2403_007f);
    cpu.jump(0x8000_02f0);
    cpu.r[3] = 0x7f;
    cpu.r[31] = 0x0010_0080;
    execute_callback(&mut kernel, &mut cpu, &mut memory, 0x0010_0080);
    assert_eq!(cpu.r[2], 32 * 1024 * 1024);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x74,
        &[0x7f, 0x0030_0000],
    )
    .unwrap();
    assert_eq!(memory.read_u32(table + 0x7f * 4).unwrap(), 0x0030_0000);
    call(&mut kernel, &mut cpu, &mut memory, 0x74, &[0x7f, builtin]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x7f, &[]).unwrap();
    assert_eq!(cpu.r[2], 32 * 1024 * 1024);
    call(&mut kernel, &mut cpu, &mut memory, 0x74, &[0x7f, 0]).unwrap();
    assert_eq!(memory.read_u32(table + 0x7f * 4).unwrap(), 0);
    assert!(matches!(
        call(&mut kernel, &mut cpu, &mut memory, 0x7f, &[]),
        Err(KernelError::Unsupported { number: 0x7f, .. })
    ));
}

#[test]
fn timer_irq_runs_guest_callback_with_real_counter_then_restores_context_without_reentry() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let mut handler = Vec::new();
    for word in [
        0x3c08_1000u32,
        0x8d09_0000,
        0xaca9_0000,
        0xaca4_0004,
        0x0000_1021,
        0x03e0_0008,
        0,
    ] {
        handler.extend_from_slice(&word.to_le_bytes());
    }
    memory.load(0x0030_0000, &handler).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x10,
        &[9, 0x0030_0000, u32::MAX, 0x6000],
    )
    .unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x14, &[9]).unwrap();
    assert_eq!(cpu.r[2], 1);
    call(&mut kernel, &mut cpu, &mut memory, 0x14, &[9]).unwrap();
    assert_eq!(cpu.r[2], 0);
    memory.write_u32(0x1000_0020, 5).unwrap();
    memory.write_u32(0x1000_0010, 0x180).unwrap();
    memory.advance(10);
    memory.hardware.intc_stat |= 1 << 3;
    cpu.cop0.r[12] &= !(1 << 16);
    assert!(!kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    assert_eq!(memory.hardware.intc_stat & (1 << 9), 1 << 9);
    cpu.cop0.r[12] |= 1 << 16;
    cpu.r[16] = 0x112233445566778899aabbccddeeff00;
    cpu.fpu.r[10] = 0xdeadbeef;
    cpu.jump(0x0010_0080);
    let saved = cpu.clone();
    assert!(kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    assert_eq!(cpu.pc, 0x0030_0000);
    assert_eq!(memory.hardware.intc_stat, 1 << 3); // ACK only selected cause.
    memory.hardware.intc_stat |= 1 << 9; // A new event during the callback.
    assert!(!kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    execute_callback(&mut kernel, &mut cpu, &mut memory, saved.pc);
    assert_eq!(memory.read_u32(0x6000).unwrap(), 5);
    assert_eq!(memory.read_u32(0x6004).unwrap(), 9);
    assert_eq!(cpu.r, saved.r);
    assert_eq!(cpu.fpu, saved.fpu);
    assert_eq!(cpu.cop0.r[12] & 6, 0);
    assert_eq!(memory.hardware.intc_stat, (1 << 9) | (1 << 3));
    call(&mut kernel, &mut cpu, &mut memory, 0x15, &[9]).unwrap();
    assert!(!kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    assert_eq!(memory.hardware.intc_stat & (1 << 9), 1 << 9);
}

#[test]
fn actual_scratchpad_dma_completion_dispatches_dmac_callback_and_acknowledges_status() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let mut handler = Vec::new();
    for word in [0x2408_0055u32, 0xaca8_0000, 0x0000_1021, 0x03e0_0008, 0] {
        handler.extend_from_slice(&word.to_le_bytes());
    }
    memory.load(0x0030_0000, &handler).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x12,
        &[9, 0x0030_0000, u32::MAX, 0x6000],
    )
    .unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x16, &[9]).unwrap();
    memory.write_u128(0x1000, 0x11223344).unwrap();
    memory.write_u32(0x1000_e000, 1).unwrap();
    memory.write_u32(0x1000_d410, 0x1000).unwrap();
    memory.write_u32(0x1000_d420, 1).unwrap();
    memory.write_u32(0x1000_d480, 0).unwrap();
    memory.write_u32(0x1000_d400, 0x101).unwrap();
    assert_eq!(memory.read_u128(0x7000_0000).unwrap(), 0x11223344);
    cpu.jump(0x0010_0080);
    assert!(kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    assert_eq!(memory.hardware.dma_stat & (1 << 9), 0);
    assert_ne!(memory.hardware.dma_stat & (1 << 25), 0); // mask survives W1C.
    execute_callback(&mut kernel, &mut cpu, &mut memory, 0x0010_0080);
    assert_eq!(memory.read_u32(0x6000).unwrap(), 0x55);
}

#[test]
fn timer3_kernel_patch_registration_has_real_mask_dispatch_and_handler_order() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let mut handler = Vec::new();
    // The legacy timer3 handler returns negative to stop the remaining chain.
    for word in [0x2408_0042u32, 0xac08_6000, 0x2402_ffff, 0x03e0_0008, 0] {
        handler.extend_from_slice(&word.to_le_bytes());
    }
    memory.load(0x0030_0000, &handler).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x10,
        &[12, 0x0040_0000, u32::MAX, 0],
    )
    .unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x74,
        &[0x12c, 0x0030_0000],
    )
    .unwrap();
    assert_ne!(memory.hardware.intc_mask & (1 << 12), 0);
    memory.hardware.intc_stat = 1 << 12;
    cpu.jump(0x0010_0080);
    assert!(kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    execute_callback(&mut kernel, &mut cpu, &mut memory, 0x0010_0080);
    assert_eq!(memory.read_u32(0x6000).unwrap(), 0x42);
    assert_eq!(memory.hardware.intc_stat, 0);
    call(&mut kernel, &mut cpu, &mut memory, 0x74, &[0x12c, 0]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x11, &[12, 1]).unwrap();
    assert_eq!(cpu.r[2], 0);
}

#[test]
fn irq_signal_resumes_a_really_blocked_waiter_after_callback_return() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    let sema = create_semaphore(&mut kernel, &mut cpu, &mut memory, 0, 1);
    let mut handler = Vec::new();
    for word in [
        0x2404_0000u32,
        0x2403_ffbd,
        0x0000_000c,
        0x0000_1021,
        0x03e0_0008,
        0,
    ] {
        handler.extend_from_slice(&word.to_le_bytes());
    }
    memory.load(0x0030_0000, &handler).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x10,
        &[9, 0x0030_0000, u32::MAX, 0],
    )
    .unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x14, &[9]).unwrap();
    cpu.jump(0x0010_0080);
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x44, &[sema]),
        Err(KernelError::NoRunnableThread)
    );
    assert!(!kernel.has_runnable_thread());
    memory.hardware.intc_stat |= 1 << 9;
    assert!(kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    execute_callback(&mut kernel, &mut cpu, &mut memory, 0x0010_0080);
    assert!(kernel.has_runnable_thread());
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.r[2] as u32, sema);
    call(&mut kernel, &mut cpu, &mut memory, 0x45, &[sema]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1);
}

#[test]
fn interrupt_waits_until_a_branch_delay_slot_has_retired() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    memory
        .load(0x0030_0000, &[0x21, 0x10, 0, 0, 8, 0, 0xe0, 3, 0, 0, 0, 0])
        .unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x10,
        &[9, 0x0030_0000, u32::MAX, 0],
    )
    .unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x14, &[9]).unwrap();
    memory.write_u32(0x0040_0000, 0x1000_0001).unwrap();
    memory.write_u32(0x0040_0004, 0).unwrap();
    cpu.jump(0x0040_0000);
    cpu.step(&mut memory).unwrap();
    assert!(cpu.in_delay_slot());
    memory.hardware.intc_stat |= 1 << 9;
    assert!(!kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.pc, 0x0040_0008);
    assert!(kernel.poll_interrupt(&mut cpu, &mut memory).unwrap());
    execute_callback(&mut kernel, &mut cpu, &mut memory, 0x0040_0008);
}

#[test]
fn legacy_find_address_can_locate_actual_installed_handlers_inside_kernel_search_window() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x74,
        &[0x83, 0x0030_0000],
    )
    .unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x74,
        &[0x5a, 0x0040_0000],
    )
    .unwrap();
    let find = |needle| {
        (0x8000_0000..0x8008_0000)
            .step_by(4)
            .find(|&address| memory.read_u32(address).unwrap() == needle)
            .unwrap()
    };
    let from_find = find(0x0030_0000) - 0x83 * 4;
    let from_copy = find(0x0040_0000) - 0x5a * 4;
    let reconstructed = (memory.read_u32(0x8000_02f0).unwrap() << 16)
        | (memory.read_u32(0x8000_02f8).unwrap() & 0xffff);
    assert_eq!(from_find, from_copy);
    assert_eq!(from_find, reconstructed);
}

#[test]
fn osd_settings_are_stateful_and_faulting_updates_leave_the_prior_configuration() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    let initial = kernel.osd_config();
    assert_eq!((initial >> 16) & 31, 1); // English.
    assert_eq!((initial >> 13) & 7, 1); // Modern OSD2, not the early Japanese kernel.
    call(&mut kernel, &mut cpu, &mut memory, 0x4b, &[0x6000]).unwrap();
    assert_eq!(memory.read_u32(0x6000).unwrap(), initial);
    let changed = (90u32 << 21) | (4 << 16) | (1 << 13) | (2 << 1) | 1;
    memory.write_u32(0x6000, changed).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x4a, &[0x6000]).unwrap();
    memory.write_u32(0x6010, 0).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x4b, &[0x6010]).unwrap();
    assert_eq!(memory.read_u32(0x6010).unwrap(), changed);
    assert!(call(&mut kernel, &mut cpu, &mut memory, 0x4a, &[0xffff_fffc]).is_err());
    assert_eq!(kernel.osd_config(), changed);
    memory.load(0x6020, &[2, 0x90, 2, 4]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x6e, &[0x6020, 4, 0]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x6f, &[0x6030, 2, 1]).unwrap();
    assert_eq!(memory.read(0x6030, 2).unwrap(), [0x90, 2]);
    assert!(call(&mut kernel, &mut cpu, &mut memory, 0x6e, &[0x6020, 4, 2]).is_err());
    call(&mut kernel, &mut cpu, &mut memory, 0x6f, &[0x6040, 4, 0]).unwrap();
    assert_eq!(memory.read(0x6040, 4).unwrap(), [2, 0x90, 2, 4]);
}

#[test]
fn sif_receive_enable_and_stop_change_channel_state_without_inventing_completion() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    let status = memory.hardware.dma_stat;
    cpu.r[2] = 0x1234;
    call(&mut kernel, &mut cpu, &mut memory, 0x78, &[]).unwrap();
    assert_eq!(memory.read_u32(0x1000_c000).unwrap(), 0x184);
    assert_eq!(memory.hardware.dma_stat, status);
    assert_eq!(cpu.r[2], 0x1234); // void ABI.
    call(&mut kernel, &mut cpu, &mut memory, 0x6b, &[]).unwrap();
    assert_eq!(memory.read_u32(0x1000_c000).unwrap(), 0);
    assert_eq!(memory.hardware.dma_stat, status);
    call(&mut kernel, &mut cpu, &mut memory, -0x78, &[]).unwrap();
    assert_eq!(memory.read_u32(0x1000_c000).unwrap(), 0x184);
    assert_eq!(memory.hardware.dma_stat, status);
}

#[test]
fn sif_software_registers_require_real_writes_and_physical_registers_use_bus_semantics() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    for register in [0x8000_0000, 0x8000_0001, 0x8000_0002] {
        call(&mut kernel, &mut cpu, &mut memory, 0x7a, &[register]).unwrap();
        assert_eq!(cpu.r[2], 0); // No fabricated command buffer or RPC init.
    }
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x79,
        &[0x8000_0001, 0x8012_3450],
    )
    .unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x7a, &[0x8000_0001]).unwrap();
    assert_eq!(cpu.r[2] as u64, 0xffff_ffff_8012_3450);
    assert!(kernel.set_sif_system_register(0x8000_0002, 1));
    call(&mut kernel, &mut cpu, &mut memory, 0x7a, &[0x8000_0002]).unwrap();
    assert_eq!(cpu.r[2], 1);
    assert!(!kernel.set_sif_system_register(0x8000_0003, 1));
    call(&mut kernel, &mut cpu, &mut memory, 0x79, &[1, 0x1234_5678]).unwrap();
    assert_eq!(memory.read_u32(0x1000_f200).unwrap(), 0x1234_5678);
    call(&mut kernel, &mut cpu, &mut memory, 0x7a, &[1]).unwrap();
    assert_eq!(cpu.r[2], 0x1234_5678);
    call(&mut kernel, &mut cpu, &mut memory, 0x79, &[3, 3]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x79, &[3, 4]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x7a, &[3]).unwrap();
    assert_eq!(cpu.r[2], 7); // EE MSFLAG write is OR, not replacement.
    let saved = cpu.r[2];
    assert!(call(&mut kernel, &mut cpu, &mut memory, 0x7a, &[0x8000_0003]).is_err());
    assert_eq!(cpu.r[2], saved);
}

#[test]
fn deci2_registers_real_endpoints_but_never_fabricates_debug_transport_delivery() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    let mut args = Vec::new();
    for word in [0x1130u32, 0x1234, 0x0030_0000, 0x2000_6000] {
        args.extend_from_slice(&word.to_le_bytes());
    }
    memory.load(0x5000, &args).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[1, 0x5000]).unwrap();
    let id = cpu.r[2] as u32;
    assert_eq!(id, 1);
    let endpoint = kernel.deci2_endpoint(id).unwrap();
    assert_eq!(endpoint.protocol, 0x1130);
    assert_eq!(endpoint.option, 0x1234);
    assert_eq!(endpoint.handler, 0x0030_0000);
    assert_eq!(endpoint.user_area, 0x2000_6000);
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[1, 0x5000]).unwrap();
    assert_eq!(cpu.r[2] as i32, -3);
    memory.write_u32(0x5000, id).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x7c,
        &[(-8i32) as u32, 0x5000],
    )
    .unwrap();
    assert!(kernel.deci2_endpoint(id).unwrap().locked);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x7c,
        &[(-8i32) as u32, 0x5000],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as i32, -8);
    memory.write_u32(0x5004, 0x48).unwrap(); // Request host destination.
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[3, 0x5000]).unwrap();
    assert_eq!(cpu.r[2] as i32, -10);
    memory.fill(0x6000, 32, 0x5a).unwrap();
    memory.write_u32(0x5004, 0x6000).unwrap();
    memory.write_u32(0x5008, 32).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x7c,
        &[(-5i32) as u32, 0x5000],
    )
    .unwrap();
    assert_eq!(cpu.r[2] as i32, -7);
    assert_eq!(memory.read(0x6000, 32).unwrap(), [0x5a; 32]);
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[4, 0x5000]).unwrap();
    assert!(kernel.deci2_endpoint(id).unwrap().locked);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x7c,
        &[(-9i32) as u32, 0x5000],
    )
    .unwrap();
    assert!(!kernel.deci2_endpoint(id).unwrap().locked);
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[2, 0x5000]).unwrap();
    assert!(kernel.deci2_endpoint(id).is_none());
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[4, 0x5000]).unwrap();
    assert_eq!(cpu.r[2] as i32, -2);
}

#[test]
fn exception_handlers_are_kept_per_cause_and_answered_with_their_address() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    for (number, cause) in [(0x0d, 1), (0x0d, 2), (0x0d, 3), (0x0e, 4), (0x0e, 13)] {
        let handler = 0x0010_0040 + cause * 8;
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            number,
            &[cause, handler],
        )
        .unwrap();
        assert_eq!(cpu.r[2] as u64, u64::from(handler));
    }
    assert_eq!(kernel.exception_handler(2), Some(0x0010_0050));
    assert_eq!(kernel.exception_handler(13), Some(0x0010_00a8));
    call(&mut kernel, &mut cpu, &mut memory, 0x0d, &[2, 0]).unwrap();
    assert_eq!(
        kernel.exception_handler(2),
        None,
        "a null handler removes it"
    );
    assert_eq!(kernel.exception_handler(5), None);
    // TLB causes only through 0x0d, the others only through 0x0e; never the
    // syscall (8), an interrupt (0) or an unaligned handler.
    for (number, arguments) in [
        (0x0d, [0, 0x0010_0040]),
        (0x0d, [4, 0x0010_0040]),
        (0x0e, [3, 0x0010_0040]),
        (0x0e, [8, 0x0010_0040]),
        (0x0e, [14, 0x0010_0040]),
        (0x0d, [1, 0x0010_0042]),
    ] {
        assert!(matches!(
            call(&mut kernel, &mut cpu, &mut memory, number, &arguments),
            Err(KernelError::Invalid { .. })
        ));
    }
    assert_eq!(
        kernel.exception_handler(1),
        Some(0x0010_0048),
        "a refused call changes nothing"
    );
}

#[test]
fn kputs_writes_its_string_to_the_ee_console_and_answers_zero() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    memory.load(0x3100, b"CRI ADX: start\n\0junk").unwrap();
    memory.load(0x3000, &0x3100u32.to_le_bytes()).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[0x10, 0x3000]).unwrap();
    assert_eq!(cpu.r[2] as i32, 0);
    memory.load(0x3100, b"again\0").unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x7c, &[0x10, 0x3000]).unwrap();
    assert_eq!(kernel.console(), (&b"CRI ADX: start\nagain"[..], 20));
}

#[test]
fn a_suspended_thread_is_not_scheduled_until_it_is_resumed() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 16]).unwrap();
    // A thread of higher priority than main, suspended before it starts
    // running: main keeps the CPU.
    let other = create_thread(&mut kernel, &mut cpu, &mut memory, 20, 0x200000);
    call(&mut kernel, &mut cpu, &mut memory, 0x37, &[other]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1, "a dormant thread cannot be suspended");
    let status = |kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, id| {
        call(kernel, cpu, memory, 0x30, &[id, 0x3400]).unwrap();
        memory.read_u32(0x3400).unwrap()
    };
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 30]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[other, 0]).unwrap();
    assert_eq!(kernel.current_thread(), other, "it runs first");
    call(&mut kernel, &mut cpu, &mut memory, 0x37, &[1]).unwrap();
    assert_eq!(cpu.r[2], 1, "it may suspend main");
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, 1), 8, "SUSPEND");
    call(&mut kernel, &mut cpu, &mut memory, 0x37, &[1]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1, "already suspended");
    for bad in [0, other, 99, u32::MAX] {
        call(&mut kernel, &mut cpu, &mut memory, 0x37, &[bad]).unwrap();
        assert_eq!(cpu.r[2] as i32, -1, "SuspendThread({bad:#x})");
    }
    // With main suspended, the other thread's sleep leaves nothing to run.
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x32, &[]),
        Err(KernelError::NoRunnableThread)
    );
    assert!(!kernel.has_runnable_thread());
}

#[test]
fn resume_puts_a_suspended_thread_back_by_its_priority() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 30]).unwrap();
    let other = create_thread(&mut kernel, &mut cpu, &mut memory, 20, 0x200000);
    call(&mut kernel, &mut cpu, &mut memory, 0x22, &[other, 0]).unwrap();
    assert_eq!(kernel.current_thread(), other);
    // The other thread suspends main and sleeps; main is woken but stays out.
    call(&mut kernel, &mut cpu, &mut memory, 0x37, &[1]).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 40]).unwrap();
    assert_eq!(kernel.current_thread(), other, "main is suspended");
    // The switch hands the CPU main's own context, so v0 is main's again.
    call(&mut kernel, &mut cpu, &mut memory, 0x39, &[1]).unwrap();
    assert_eq!(kernel.current_thread(), 1, "resumed main has priority 30");
    call(&mut kernel, &mut cpu, &mut memory, 0x39, &[other]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1, "not suspended");
}

#[test]
fn priority_zero_is_the_highest_and_a_valid_one() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    // libcdvd's sceCdInitEeCB(0, ...) creates its callback thread so.
    let callback = create_thread(&mut kernel, &mut cpu, &mut memory, 0, 0x200000);
    assert!(callback as i32 > 0, "CreateThread with priority 0");
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 0]).unwrap();
    assert!(cpu.r[2] as i32 >= 0, "ChangeThreadPriority to 0");
    call(&mut kernel, &mut cpu, &mut memory, 0x29, &[0, 128]).unwrap();
    assert_eq!(cpu.r[2] as i32, -1, "128 is past the last priority");
    assert_eq!(
        create_thread(&mut kernel, &mut cpu, &mut memory, 128, 0x210000) as i32,
        -1
    );
}

#[test]
fn create_thread_accepts_stack_allocated_inside_executable_data_segment() {
    let (mut kernel, mut cpu, mut memory) = boot(b"");
    initialize(&mut kernel, &mut cpu, &mut memory);
    // Real commercial games (e.g. Thunder Force VI) allocate static thread
    // stacks as global variables in .bss or .data within the executable's PT_LOAD range.
    let thid = create_thread(&mut kernel, &mut cpu, &mut memory, 16, 0x0010_0200);
    assert!(thid as i32 > 0, "CreateThread within executable segment");
}
