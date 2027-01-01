use psp::devices::Devices;
use psp::kernel::{INTERRUPT_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, Psp};

#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

const ENTRY: u32 = 0x0880_4000;
const HANDLER: u32 = ENTRY + 0x220;
const NAME: u32 = ENTRY + 0x1000;
const OUT: u32 = ENTRY + 0x3000;
const RETURN: u32 = ENTRY + 0x30;
const STUB: u32 = ENTRY + 0x1a0;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x5000,
            flags: 7,
        }],
        ENTRY + 0x4000,
    )
    .unwrap();
    memory.load(NAME, b"IRQ waiter\0").unwrap();
    (kernel, cpu, memory)
}

fn call(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> u32 {
    cpu.r[4..10].fill(0);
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

fn intr(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    call(kernel, cpu, memory, "InterruptManager", nid, args)
}

fn register(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, sub: u32) {
    assert_eq!(
        intr(kernel, cpu, memory, 0xca04_a2b9, &[30, sub, HANDLER, OUT]),
        0
    );
    assert_eq!(intr(kernel, cpu, memory, 0xfb8e_22ec, &[30, sub]), 0);
}

fn vblank(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory) {
    let deadline = Devices::next_vblank(kernel.clock_us);
    kernel.advance_cycles(((deadline - kernel.clock_us) * 222).try_into().unwrap());
    kernel.poll_scheduler(cpu, memory).unwrap();
}

fn words(memory: &mut Memory, address: u32, data: &[u32]) {
    let bytes: Vec<u8> = data.iter().flat_map(|word| word.to_le_bytes()).collect();
    memory.load(address, &bytes).unwrap();
}

fn execute_handler(cpu: &mut Cpu, memory: &mut Memory) {
    for _ in 0..64 {
        if cpu.pc == INTERRUPT_RETURN {
            return;
        }
        cpu.step(memory).unwrap();
    }
    panic!("guest interrupt handler did not return: PC={:#x}", cpu.pc);
}

#[test]
fn registration_is_disabled_until_enabled_and_guest_entry_restores_gp_and_stack() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let registered_gp = cpu.r[28];
    words(
        &mut memory,
        HANDLER,
        &[
            0xaca4_0000, // sw a0, 0(a1)
            0xacbc_0004, // sw gp, 4(a1)
            0xacbd_0008, // sw sp, 8(a1)
            0x03e0_0008,
            0, // jr ra; nop
        ],
    );
    assert_eq!(
        intr(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xca04_a2b9,
            &[30, 3, HANDLER, OUT]
        ),
        0
    );
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.pc, ENTRY);
    assert_eq!(memory.read_u32(OUT).unwrap(), 0);
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0xfb8e_22ec, &[30, 3]),
        0
    );
    cpu.r[28] = 0x0912_3450;
    let saved = cpu.clone();
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.pc, HANDLER);
    assert_eq!(&cpu.r[4..8], &[3, OUT, 0, 0]);
    assert_eq!(cpu.r[25], HANDLER);
    assert_eq!(cpu.r[28], registered_gp);
    assert_eq!(cpu.r[31], INTERRUPT_RETURN);
    assert_eq!(cpu.r[29] & 15, 0);
    let thread_stack = kernel.threads().find(|t| t.id == 1).unwrap().stack;
    assert!(!(thread_stack.address..thread_stack.address + thread_stack.size).contains(&cpu.r[29]));
    memory.check_range(cpu.r[29] - 4096, 4096 + 96).unwrap();
    execute_handler(&mut cpu, &mut memory);
    assert_eq!(memory.read_u32(OUT).unwrap(), 3);
    assert_eq!(memory.read_u32(OUT + 4).unwrap(), registered_gp);
    assert_ne!(memory.read_u32(OUT + 8).unwrap(), saved.r[29]);
    cpu.r[2] = u32::MAX; // Subinterrupt return values do not become syscall results.
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.r, saved.r);
    assert_eq!((cpu.pc, cpu.next_pc), (saved.pc, saved.next_pc));
}

#[test]
fn interrupt_restores_full_cpu_and_pending_delay_slot_but_clears_ll_reservation() {
    let (mut kernel, mut cpu, mut memory) = setup();
    register(&mut kernel, &mut cpu, &mut memory, 0);
    let stack = cpu.r[29];
    for i in 1..32 {
        cpu.r[i] = 0x1200_0000 | i as u32;
    }
    cpu.r[29] = stack;
    cpu.r[4] = OUT;
    cpu.hi = 0x1122_3344;
    cpu.lo = 0xaabb_ccdd;
    cpu.fpu.r = std::array::from_fn(|i| 0x7f80_0001 + i as u32);
    cpu.fpu.fcr31 = 0x0180_0003;
    cpu.vfpu.registers = std::array::from_fn(|i| 0x3f00_0000 + i as u32);
    cpu.vfpu.control = std::array::from_fn(|i| 0x1000 + i as u32);
    words(
        &mut memory,
        ENTRY,
        &[
            (0x30 << 26) | (4 << 21) | (8 << 16), // ll t0, 0(a0)
            (4 << 26) | 3,                        // beq zero, zero, ENTRY+0x14
            (0x38 << 26) | (4 << 21) | (8 << 16), // sc in the delay slot
        ],
    );
    memory.write_u32(OUT, 7).unwrap();
    cpu.jump(ENTRY);
    cpu.step(&mut memory).unwrap();
    cpu.r[8] = 99;
    cpu.step(&mut memory).unwrap();
    assert!(cpu.in_delay_slot());
    let saved = cpu.clone();
    let generation = memory.write_generation();
    vblank(&mut kernel, &mut cpu, &mut memory);
    cpu.r.fill(0);
    cpu.hi = 0;
    cpu.lo = 0;
    cpu.fpu.r.fill(0);
    cpu.fpu.fcr31 = 0;
    cpu.vfpu.registers.fill(0);
    cpu.vfpu.control.fill(0);
    cpu.jump(INTERRUPT_RETURN);
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.r, saved.r);
    assert_eq!((cpu.hi, cpu.lo), (saved.hi, saved.lo));
    assert_eq!(cpu.fpu, saved.fpu);
    assert_eq!(cpu.vfpu, saved.vfpu);
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.in_delay_slot()),
        (ENTRY + 8, ENTRY + 0x14, true)
    );
    assert_eq!(memory.write_generation(), generation);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[8], 0);
    assert_eq!(memory.read_u32(OUT).unwrap(), 7);
    assert_eq!(cpu.pc, ENTRY + 0x14);
    assert!(!cpu.in_delay_slot());
}

fn machine() -> Psp {
    let mut bytes = image(ENTRY, false, "interrupt", None, 0xd632_acdb);
    word(&mut bytes, 0x16c, ENTRY + 0x100);
    word(&mut bytes, 0x170, ENTRY + 0x128);
    for (at, name, nids, stub) in [
        (0x200, ENTRY + 0x130, ENTRY + 0x170, STUB),
        (0x214, ENTRY + 0x150, ENTRY + 0x180, STUB + 32),
    ] {
        word(&mut bytes, at, name);
        bytes[at + 8] = 5;
        half(&mut bytes, at + 10, 4);
        word(&mut bytes, at + 12, nids);
        word(&mut bytes, at + 16, stub);
    }
    bytes[0x230..0x241].copy_from_slice(b"InterruptManager\0");
    bytes[0x250..0x261].copy_from_slice(b"ThreadManForUser\0");
    for (i, nid) in [
        0xca04_a2b9,
        0xfb8e_22ec,
        0x8a38_9411,
        0xd61e_6961,
        0xd6da_4ba1,
        0x4e3a_1105,
        0x3f53_e640,
        0xcead_eb47,
    ]
    .into_iter()
    .enumerate()
    {
        word(&mut bytes, 0x270 + i * 4, nid);
    }
    Psp::boot_elf(&bytes).unwrap()
}

fn guest_call(psp: &mut Psp, index: u32, args: &[u32]) -> u32 {
    let cpu = psp.cpu_mut();
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    cpu.r[31] = RETURN;
    cpu.jump(STUB + index * 8);
    for _ in 0..128 {
        psp.step().unwrap();
        if psp.cpu().pc == RETURN {
            return psp.cpu().r[2];
        }
    }
    panic!("interrupt syscall failed to return: PC={:#x}", psp.cpu().pc);
}

#[test]
fn idle_semaphore_wait_is_woken_by_real_guest_vblank_handler_and_module_gp() {
    let mut psp = machine();
    psp.memory_mut().load(NAME, b"idle IRQ\0").unwrap();
    let sema = guest_call(&mut psp, 4, &[NAME, 0, 0, 1, 0]);
    psp.memory_mut().write_u32(OUT + 4, sema).unwrap();
    words(
        psp.memory_mut(),
        HANDLER,
        &[
            0x27bd_fff0,
            0xafbf_000c, // reserve stack and save ra
            0x8ca8_0000,
            0x2508_0001,
            0xaca8_0000, // ++common[0]
            0xacbc_0008, // common[2] = handler module gp
            0x8ca4_0004,
            0x2405_0001, // a0 = sema, a1 = 1
            (3 << 26) | ((STUB + 6 * 8) >> 2 & 0x03ff_ffff),
            0,
            0x8fbf_000c,
            0x27bd_0010,
            0x03e0_0008,
            0,
        ],
    );
    psp.cpu_mut().r[28] = 0x0912_3450;
    assert_eq!(guest_call(&mut psp, 0, &[30, 0, HANDLER, OUT]), 0);
    assert_eq!(guest_call(&mut psp, 1, &[30, 0]), 0);
    psp.cpu_mut().r[16] = 0x1234_5678;
    let stack = psp.cpu().r[29];
    assert_eq!(guest_call(&mut psp, 5, &[sema, 1, 0]), 0);
    assert_eq!(psp.memory().read_u32(OUT).unwrap(), 1);
    assert_eq!(psp.memory().read_u32(OUT + 8).unwrap(), ENTRY + 0x150);
    assert_eq!(psp.cpu().pc, RETURN);
    assert_eq!(psp.cpu().r[16], 0x1234_5678);
    assert_eq!((psp.cpu().r[28], psp.cpu().r[29]), (0x0912_3450, stack));
    let kernel = psp.kernel().unwrap();
    assert!(kernel.clock_us >= Devices::next_vblank(0));
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(
        kernel.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(
        kernel
            .calls()
            .iter()
            .filter(|c| c.nid == 0x3f53_e640)
            .count(),
        1
    );
}

#[test]
fn invalid_slots_duplicates_and_enable_before_registration_preserve_ownership() {
    let (mut kernel, mut cpu, mut memory) = setup();
    for (irq, sub, expected) in [
        (30, 16, 0x8002_0065),
        (30, 32, 0x8002_0065),
        (30, 18, 0x8002_0067),
        (67, 0, 0x8002_0065),
        (0, 0, 0x8002_0068),
    ] {
        assert_eq!(
            intr(
                &mut kernel,
                &mut cpu,
                &mut memory,
                0xca04_a2b9,
                &[irq, sub, HANDLER, OUT]
            ),
            expected
        );
    }
    for handler in [HANDLER + 1, 0xdead_beec] {
        assert_eq!(
            intr(
                &mut kernel,
                &mut cpu,
                &mut memory,
                0xca04_a2b9,
                &[30, 0, handler, OUT]
            ),
            0x8002_00d3
        );
    }
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0xd61e_6961, &[30, 0]),
        0x8002_0068
    );
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0x8a38_9411, &[30, 0]),
        0
    );
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0xfb8e_22ec, &[30, 0]),
        0
    );
    assert_eq!(
        intr(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xca04_a2b9,
            &[30, 0, 0, 7]
        ),
        0
    );
    assert_eq!(
        intr(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xca04_a2b9,
            &[30, 0, HANDLER, OUT]
        ),
        0
    );
    assert_eq!(
        intr(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xca04_a2b9,
            &[30, 0, HANDLER + 4, 99]
        ),
        0x8002_0067
    );
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.pc, HANDLER);
    assert_eq!(cpu.r[5], OUT);
}

#[test]
fn disabled_or_released_pending_slots_do_not_run_after_the_current_handler() {
    let (mut kernel, mut cpu, mut memory) = setup();
    for sub in 0..3 {
        register(&mut kernel, &mut cpu, &mut memory, sub);
    }
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.r[4], 0);
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0x8a38_9411, &[30, 1]),
        0
    );
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0xd61e_6961, &[30, 2]),
        0
    );
    // Releasing this active slot cancels future events, not the saved frame.
    assert_eq!(
        intr(&mut kernel, &mut cpu, &mut memory, 0xd61e_6961, &[30, 0]),
        0
    );
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.pc, ENTRY);
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.pc, ENTRY);
}

#[test]
fn masked_vblank_events_are_skipped_and_large_unmasked_advances_coalesce() {
    let (mut kernel, mut cpu, mut memory) = setup();
    register(&mut kernel, &mut cpu, &mut memory, 0);
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "Kernel_Library",
            0x0929_68f4,
            &[]
        ),
        1
    );
    kernel.advance_cycles(222 * 100_000);
    kernel.poll_scheduler(&mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.pc, ENTRY);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "Kernel_Library",
        0x5f10_d406,
        &[1],
    );
    assert_eq!(cpu.pc, ENTRY);
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.pc, HANDLER);
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    kernel.advance_cycles(222 * 100_000);
    kernel.poll_scheduler(&mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.pc, HANDLER);
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.pc, ENTRY);
    kernel.poll_scheduler(&mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.pc, ENTRY);
}

#[test]
fn semaphore_signaling_readies_a_higher_priority_thread_without_preempting_the_isr() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let sema = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xd6da_4ba1,
        &[NAME, 0, 0, 1, 0],
    );
    let worker = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x446d_8de6,
        &[NAME, ENTRY + 0x100, 0x10, 0x4000, 0, 0],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xf475_845d,
        &[worker, 0, 0],
    );
    assert_eq!(kernel.current_thread(), worker);
    cpu.jump(ENTRY + 0x140);
    cpu.r[16] = 0x1122_3344;
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0x4e3a_1105,
        &[sema, 1, 0],
    );
    assert_eq!(kernel.current_thread(), 1);
    register(&mut kernel, &mut cpu, &mut memory, 0);
    vblank(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.pc, HANDLER);
    cpu.jump(HANDLER + 0x20);
    cpu.r[16] = 0x5566_7788;
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "ThreadManForUser",
            0x3f53_e640,
            &[sema, 1]
        ),
        0
    );
    assert_eq!(
        kernel.threads().find(|t| t.id == worker).unwrap().state,
        ThreadState::Ready
    );
    kernel.poll_scheduler(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(
        (cpu.pc, cpu.r[16], cpu.r[31]),
        (HANDLER + 0x20, 0x5566_7788, INTERRUPT_RETURN)
    );
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(kernel.current_thread(), worker);
    assert_eq!(
        (cpu.pc, cpu.r[16], cpu.r[2]),
        (ENTRY + 0x140, 0x1122_3344, 0)
    );
}

#[test]
fn blocking_services_from_isr_return_illegal_context_without_mutating_waits() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let sema = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xd6da_4ba1,
        &[NAME, 0, 1, 1, 0],
    );
    register(&mut kernel, &mut cpu, &mut memory, 0);
    vblank(&mut kernel, &mut cpu, &mut memory);
    let now = kernel.clock_us;
    for (nid, args) in [(0xcead_eb47, vec![100]), (0x4e3a_1105, vec![sema, 1, 0])] {
        assert_eq!(
            call(
                &mut kernel,
                &mut cpu,
                &mut memory,
                "ThreadManForUser",
                nid,
                &args
            ),
            0x8002_0064
        );
        assert_eq!(kernel.clock_us, now);
        assert_eq!(kernel.current_thread(), 1);
        assert_eq!(
            kernel.threads().find(|t| t.id == 1).unwrap().state,
            ThreadState::Running
        );
        assert_eq!(cpu.pc, HANDLER);
    }
    kernel
        .handle_interrupt_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "ThreadManForUser",
            0x58b1_f937,
            &[sema, 1]
        ),
        0
    );
}

#[test]
fn blocking_ge_sync_from_isr_is_rejected_before_advancing_a_list() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let list = ENTRY + 0x5000;
    words(&mut memory, list, &[0x0f00_0000, 0x0c00_0000]);
    let id = kernel.ge.enqueue(list, list).unwrap();
    register(&mut kernel, &mut cpu, &mut memory, 0);
    vblank(&mut kernel, &mut cpu, &mut memory);
    let before = kernel.ge.stats();
    for (nid, args) in [(0xb287_bd61, vec![0]), (0x0344_4eb4, vec![id, 0])] {
        assert_eq!(
            call(&mut kernel, &mut cpu, &mut memory, "sceGe_user", nid, &args),
            0x8002_0064
        );
        assert_eq!(
            kernel.ge.list_status(id).unwrap(),
            psp::ge::ListStatus::Queued
        );
        assert_eq!(kernel.ge.list_pc(id).unwrap(), list);
        assert_eq!(kernel.ge.stats(), before);
        assert_eq!(cpu.pc, HANDLER);
    }
    // Polling is legal in interrupt context and can observe a stalled list.
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceGe_user",
            0xb287_bd61,
            &[1]
        ),
        3
    );
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceGe_user",
            0x0344_4eb4,
            &[id, 1]
        ),
        3
    );
    kernel.ge.cancel(id).unwrap();
    // An already-complete GE is still subject to the mode-0 context rule.
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceGe_user",
            0xb287_bd61,
            &[0]
        ),
        0x8002_0064
    );
}
