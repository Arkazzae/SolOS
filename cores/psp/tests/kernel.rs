use psp::kernel::{Allocator, Kernel, THREAD_RETURN, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;

#[test]
fn rescheduling_the_same_thread_clears_a_linked_load_without_a_memory_write() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let data = ENTRY + 0x1800;
    memory.write_u32(data, 7).unwrap();
    memory
        .write_u32(ENTRY, (0x30 << 26) | (4 << 21) | (8 << 16))
        .unwrap();
    memory
        .write_u32(ENTRY + 4, (0x38 << 26) | (4 << 21) | (8 << 16))
        .unwrap();
    cpu.r[4] = data;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[8], 7);
    let generation = memory.write_generation();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x9123_54a7,
        &[0],
    );
    assert_eq!(memory.write_generation(), generation);
    cpu.r[4] = data;
    cpu.r[8] = 99;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[8], 0);
    assert_eq!(memory.read_u32(data).unwrap(), 7);
}

#[test]
fn open_psid_is_stable_configurable_and_writes_exactly_sixteen_bytes() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let initial = kernel.open_psid;
    memory.load(ENTRY + 0x1200, &[0xa5; 18]).unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceOpenPSID",
            0xc69b_ebce,
            &[ENTRY + 0x1201]
        ),
        0
    );
    assert_eq!(memory.read(ENTRY + 0x1201, 16).unwrap(), initial);
    assert_eq!(memory.read_u8(ENTRY + 0x1200).unwrap(), 0xa5);
    assert_eq!(memory.read_u8(ENTRY + 0x1211).unwrap(), 0xa5);
    kernel.open_psid = [0x42; 16];
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "sceOpenPSID",
        0xc69b_ebce,
        &[ENTRY + 0x1300],
    );
    assert_eq!(memory.read(ENTRY + 0x1300, 16).unwrap(), [0x42; 16]);
    memory.load(0x09ff_fff8, &[0x55; 8]).unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceOpenPSID",
            0xc69b_ebce,
            &[0x09ff_fff8]
        ),
        0x8002_00d3
    );
    assert_eq!(memory.read(0x09ff_fff8, 8).unwrap(), [0x55; 8]);
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(ENTRY + 0x1000, b"worker\0").unwrap();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x2000,
            flags: 7,
        }],
        0x0880_c000,
    )
    .unwrap();
    (kernel, cpu, memory)
}

#[test]
fn peripheral_callback_registration_validates_uid_and_guest_pointer_alignment() {
    let (mut kernel, mut cpu, mut memory) = setup();
    memory.load(ENTRY + 0x1100, b"fatms0:\0").unwrap();
    memory.write_u32(ENTRY + 0x1200, 1).unwrap(); // Thread UID, not a callback.
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "IoFileMgrForUser",
            0x54f5_fb11,
            &[ENTRY + 0x1100, 0x0241_5821, ENTRY + 0x1200, 4, 0, 0]
        ),
        0x8002_01a1
    );
    let value = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "IoFileMgrForUser",
        0x54f5_fb11,
        &[ENTRY + 0x1100, 0x0241_5821, ENTRY + 0x1201, 4, 0, 0],
    );
    assert_ne!(value & 0x8000_0000, 0); // Guest error; execution remains usable.
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceUmdUser",
            0xaee7_404d,
            &[1, 0, 0, 0, 0, 0]
        ),
        0x8002_01a1
    );
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "scePower",
            0x04b7_766e,
            &[0, 1, 0, 0, 0, 0]
        ),
        0x8002_01a1
    );
}

fn call(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> u32 {
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

#[test]
fn allocations_exclude_code_and_bss_and_coalesce_after_free() {
    let occupied = LoadedSegment {
        address: ENTRY,
        size: 0x100000,
        flags: 7,
    };
    let mut allocator = Allocator::new(&[occupied]);
    let total = allocator.total();
    let low = allocator.allocate(0x2000, 256, false, None).unwrap();
    assert_eq!(low.address, 0x0880_0000);
    let after = allocator.allocate(0x10000, 4096, false, None).unwrap();
    assert!(after.address >= ENTRY + 0x100000);
    let high = allocator.allocate(0x1000, 4096, true, None).unwrap();
    assert_eq!(high.address + high.size, 0x0a00_0000);
    assert!(allocator.allocate(0x100, 256, false, Some(ENTRY)).is_none());
    assert!(allocator.allocate(u32::MAX, 256, false, None).is_none());
    for block in [low, after, high] {
        allocator.release(block);
    }
    assert_eq!(allocator.total(), total);
}

#[test]
fn sdk_and_compiler_versions_have_observable_state() {
    let (mut kernel, mut cpu, mut memory) = setup();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "SysMemUserForUser",
        0x3420_61e5,
        &[0x0307_0010],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "SysMemUserForUser",
        0xf77d_77cb,
        &[0x0004_0001],
    );
    assert_eq!(kernel.compiled_sdk, 0x0307_0010);
    assert_eq!(kernel.compiler_version, 0x0004_0001);
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "SysMemUserForUser",
            0xfc11_4573,
            &[]
        ),
        0x0307_0010
    );
}

#[test]
fn memory_blocks_use_ids_and_free_returns_memory() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let free = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "SysMemUserForUser",
        0xf919_f628,
        &[],
    );
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "SysMemUserForUser",
        0x237d_bd4f,
        &[2, ENTRY + 0x1000, 0, 0x1000, 0],
    );
    assert!((0x100..0x8000_0000).contains(&id));
    let address = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "SysMemUserForUser",
        0x9d9a_5ba1,
        &[id],
    );
    memory.write_u32(address, 0xaabb_ccdd).unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        free - 0x1000
    );
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "SysMemUserForUser",
            0xb6d6_1d02,
            &[id]
        ),
        0
    );
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        free
    );
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "SysMemUserForUser",
            0x9d9a_5ba1,
            &[id]
        ),
        0x8002_00cb
    );
}

#[test]
fn module_return_starts_created_game_thread_with_its_own_stack_and_args() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let module_stack = cpu.r[29];
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x446d_8de6,
        &[ENTRY + 0x1000, ENTRY + 0x100, 0x20, 0x4000, 0, 0],
    );
    memory.load(ENTRY + 0x1100, b"argument").unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "ThreadManForUser",
            0xf475_845d,
            &[id, 8, ENTRY + 0x1100]
        ),
        0
    );
    assert_eq!(kernel.current_thread(), 1);
    cpu.r[2] = 0;
    kernel.handle_return(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.current_thread(), id);
    assert_eq!(cpu.pc, ENTRY + 0x100);
    assert_eq!(cpu.r[28], 0x0880_c000);
    assert_eq!(cpu.r[31], THREAD_RETURN);
    assert_eq!(cpu.r[4], 8);
    assert_eq!(memory.read(cpu.r[5], 8).unwrap(), b"argument");
    assert_ne!(cpu.r[29], module_stack);
    assert_eq!(
        kernel.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Exited
    );
    assert_eq!(kernel.exit_status, None);
    cpu.r[2] = 7;
    kernel.handle_return(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.exit_status, Some(7));
}

#[test]
fn higher_priority_thread_preempts_and_returns_to_saved_context() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x446d_8de6,
        &[ENTRY + 0x1000, ENTRY + 0x100, 0x10, 0x4000, 0, 0],
    );
    cpu.r[16] = 0x1234_5678;
    cpu.jump(ENTRY + 0x200);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xf475_845d,
        &[id, 0, 0],
    );
    assert_eq!(kernel.current_thread(), id);
    cpu.r[16] = 0;
    cpu.r[2] = 0;
    kernel.handle_return(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.r[16], 0x1234_5678);
    assert_eq!(cpu.pc, ENTRY + 0x200);
}

#[test]
fn delay_advances_virtual_clock_when_no_other_thread_is_ready() {
    let (mut kernel, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "ThreadManForUser",
            0xcead_eb47,
            &[1234]
        ),
        0
    );
    assert_eq!(kernel.clock_us, 1234);
    assert!(kernel.running());
}

#[test]
fn thread_local_area_is_reserved_above_arguments_and_contains_its_uid() {
    let (kernel, cpu, memory) = setup();
    assert_eq!(
        memory.read_u32(cpu.r[26] + 0xc0).unwrap(),
        kernel.current_thread()
    );
    assert_eq!(
        memory.read_u32(cpu.r[26] + 0xc8).unwrap(),
        kernel.threads().next().unwrap().stack.address
    );
    assert!(cpu.r[5] + cpu.r[4] <= cpu.r[26]);
    assert_eq!(memory.read_u32(cpu.r[26] + 0xf8).unwrap(), u32::MAX);
}

#[test]
fn impose_setter_takes_values_and_getter_writes_pointers() {
    let (mut kernel, mut cpu, mut memory) = setup();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceImpose",
            0x36aa_6e91,
            &[2, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceImpose",
            0x24fd_7bcf,
            &[ENTRY + 0x1100, ENTRY + 0x1104]
        ),
        0
    );
    assert_eq!(memory.read_u32(ENTRY + 0x1100).unwrap(), 2);
    assert_eq!(memory.read_u32(ENTRY + 0x1104).unwrap(), 0);
}

#[test]
fn callback_runs_guest_code_and_restores_callers_registers_and_pc() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xe81c_af8f,
        &[ENTRY + 0x1000, ENTRY + 0x100, 123],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xc11b_a8c4,
        &[id, 456],
    );
    cpu.jump(ENTRY + 0x200);
    cpu.r[16] = 0xabcd;
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x349d_6d6c,
        &[],
    );
    assert_eq!(cpu.pc, ENTRY + 0x100);
    assert_eq!(&cpu.r[4..7], &[1, 456, 123]);
    assert_eq!(cpu.r[31], psp::kernel::CALLBACK_RETURN);
    cpu.r[16] = 0;
    cpu.r[2] = 0;
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.pc, ENTRY + 0x200);
    assert_eq!(cpu.r[16], 0xabcd);
    assert_eq!(cpu.r[2], 1);
}

#[test]
fn semaphore_wait_blocks_and_signal_resumes_the_waiting_thread() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let sema = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xd6da_4ba1,
        &[ENTRY + 0x1000, 0, 0, 1, 0],
    );
    let thread = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x446d_8de6,
        &[ENTRY + 0x1000, ENTRY + 0x100, 0x10, 0x4000, 0, 0],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xf475_845d,
        &[thread, 0, 0],
    );
    assert_eq!(kernel.current_thread(), thread);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x4e3a_1105,
        &[sema, 1, 0],
    );
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(
        kernel.threads().find(|t| t.id == thread).unwrap().state,
        ThreadState::WaitingSema { id: sema, count: 1 }
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x3f53_e640,
        &[sema, 1],
    );
    assert_eq!(kernel.current_thread(), thread);
    assert_eq!(cpu.r[2], 0);
}
