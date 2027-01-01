use psp::ge::ListStatus;
use psp::kernel::{CALLBACK_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const LIST: u32 = ENTRY + 0x1000;
const CALLBACK: u32 = ENTRY + 0x200;
const OPTIONS: u32 = ENTRY + 0x2000;
const CONTEXT: u32 = ENTRY + 0x3000;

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
    (kernel, cpu, memory)
}

fn words(memory: &mut Memory, address: u32, data: &[u32]) {
    for (i, word) in data.iter().enumerate() {
        memory.write_u32(address + i as u32 * 4, *word).unwrap();
    }
}

fn call(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "sceGe_user".into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

fn register(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, finish: bool) -> u32 {
    let data = if finish {
        [0, 0, CALLBACK, 77]
    } else {
        [CALLBACK, 55, 0, 0]
    };
    words(memory, OPTIONS, &data);
    call(kernel, cpu, memory, 0xa4fc_06a4, &[OPTIONS])
}

#[test]
fn ge_interrupt_defers_semaphore_preemption_until_interrupt_return() {
    fn thread_call(
        kernel: &mut Kernel,
        cpu: &mut Cpu,
        memory: &mut Memory,
        nid: u32,
        args: &[u32],
    ) -> u32 {
        cpu.r[4..10].fill(0);
        cpu.r[4..4 + args.len()].copy_from_slice(args);
        kernel
            .invoke(
                &Import {
                    library: "ThreadManForUser".into(),
                    nid,
                    stub: ENTRY,
                },
                cpu,
                memory,
            )
            .unwrap();
        cpu.r[2]
    }

    let (mut kernel, mut cpu, mut memory) = setup();
    let name = ENTRY + 0x1800;
    memory.load(name, b"GE waiter\0").unwrap();
    let sema = thread_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xd6da_4ba1,
        &[name, 0, 0, 1, 0],
    );
    let worker = thread_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x446d_8de6,
        &[name, ENTRY + 0x100, 0x10, 0x4000, 0, 0],
    );
    thread_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xf475_845d,
        &[worker, 0, 0],
    );
    assert_eq!(kernel.current_thread(), worker);
    let worker_resume = ENTRY + 0x140;
    cpu.jump(worker_resume);
    cpu.r[16] = 0x1122_3344;
    thread_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x4e3a_1105,
        &[sema, 1, 0],
    );
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(
        kernel.threads().find(|t| t.id == worker).unwrap().state,
        ThreadState::WaitingSema { id: sema, count: 1 }
    );

    let cb = register(&mut kernel, &mut cpu, &mut memory, true);
    words(&mut memory, LIST, &[0x0f00_002a, 0x0c00_0000]);
    let main_resume = ENTRY + 0x300;
    cpu.jump(main_resume);
    cpu.r[16] = 0xaabb_ccdd;
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, 0, cb, 0],
    );
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.pc, CALLBACK);
    assert_eq!(cpu.r[31], CALLBACK_RETURN);
    // This is the ISR's continuation after its SignalSema syscall, which
    // makes the higher-priority worker ready but must not switch to it yet.
    let interrupt_resume = CALLBACK + 0x20;
    cpu.jump(interrupt_resume);
    cpu.r[16] = 0x5566_7788;
    assert_eq!(
        thread_call(&mut kernel, &mut cpu, &mut memory, 0x3f53_e640, &[sema, 1],),
        0
    );
    assert_eq!(
        kernel.threads().find(|t| t.id == worker).unwrap().state,
        ThreadState::Ready
    );
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.pc, interrupt_resume);
    assert_eq!(cpu.r[16], 0x5566_7788);
    assert_eq!(cpu.r[31], CALLBACK_RETURN);
    kernel.poll_scheduler(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.pc, interrupt_resume);
    assert_eq!(cpu.r[16], 0x5566_7788);

    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.pc, main_resume);
    assert_eq!(cpu.r[16], 0xaabb_ccdd);
    assert_eq!(cpu.r[2], id);
    kernel.poll_scheduler(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.current_thread(), worker);
    assert_eq!(cpu.pc, worker_resume);
    assert_eq!(cpu.r[16], 0x1122_3344);
    assert_eq!(cpu.r[2], 0);
}

#[test]
fn ge_interrupt_return_cannot_restore_a_stale_linked_load_reservation() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let cb = register(&mut kernel, &mut cpu, &mut memory, true);
    words(&mut memory, LIST, &[0x0f00_0000, 0x0c00_0000]);
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, LIST, cb, 0],
    );
    let data = ENTRY + 0x1800;
    memory.write_u32(data, 7).unwrap();
    words(
        &mut memory,
        ENTRY,
        &[
            (0x30 << 26) | (4 << 21) | (8 << 16),
            (0x38 << 26) | (4 << 21) | (8 << 16),
        ],
    );
    cpu.jump(ENTRY);
    cpu.r[4] = data;
    cpu.step(&mut memory).unwrap();
    cpu.r[8] = 99;
    let generation = memory.write_generation();
    kernel.ge.update_stall(id, 0).unwrap();
    kernel.pump_ge(&mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.pc, CALLBACK);
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(memory.write_generation(), generation);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[8], 0);
    assert_eq!(memory.read_u32(data).unwrap(), 7);
}

#[test]
fn retail_enqueue_options_accept_uncached_list_and_thirty_two_stacks() {
    let (mut kernel, mut cpu, mut memory) = setup();
    words(&mut memory, LIST, &[0x0f00_0000, 0x0c00_0000]);
    words(&mut memory, OPTIONS, &[16, 0, 32, CONTEXT]);
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST | 0x4000_0000, LIST | 0x4000_0000, u32::MAX, OPTIONS],
    );
    assert_eq!(kernel.ge.list_status(id).unwrap(), ListStatus::Stalled);
    call(&mut kernel, &mut cpu, &mut memory, 0xe0d6_8148, &[id, 0]);
    assert_eq!(kernel.ge.list_status(id).unwrap(), ListStatus::Done);
}

#[test]
fn suspended_signal_resumes_after_interrupt_returns_and_restores_cpu() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let cb = register(&mut kernel, &mut cpu, &mut memory, false);
    words(
        &mut memory,
        LIST,
        &[
            0x0e01_1234,
            0x0c00_0000,
            0x1008_0000,
            0x0f00_0000,
            0x0c00_0000,
        ],
    );
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, 0, cb, 0],
    );
    assert_eq!(cpu.pc, CALLBACK);
    assert_eq!(&cpu.r[4..6], &[0x1234, 55]);
    assert_eq!(cpu.r[31], CALLBACK_RETURN);
    assert_eq!(kernel.ge.list_status(id).unwrap(), ListStatus::Stalled);
    cpu.r[2] = 0xdead_beef;
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.pc, ENTRY);
    assert_eq!(cpu.r[2], id);
    kernel.pump_ge(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.ge.list_status(id).unwrap(), ListStatus::Done);
    assert_eq!(kernel.ge.get_command(0x10).unwrap(), 0x1008_0000);
}

#[test]
fn finish_callback_sees_list_context_and_blocks_the_next_list_until_return() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let cb = register(&mut kernel, &mut cpu, &mut memory, true);
    words(&mut memory, OPTIONS, &[16, CONTEXT, 0, 0]);
    words(&mut memory, LIST, &[0x1008_0000, 0x0f00_002a, 0x0c00_0000]);
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, 0, cb, OPTIONS],
    );
    assert_eq!(cpu.pc, CALLBACK);
    assert_eq!(&cpu.r[4..6], &[42, 77]);
    assert_eq!(kernel.ge.get_command(0x10).unwrap(), 0x1008_0000);
    let next = kernel.ge.enqueue(LIST + 0x100, 0).unwrap();
    words(
        &mut memory,
        LIST + 0x100,
        &[0x1009_0000, 0x0f00_0000, 0x0c00_0000],
    );
    kernel.pump_ge(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.ge.list_status(next).unwrap(), ListStatus::Queued);
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.r[2], id);
    assert_eq!(kernel.ge.get_command(0x10).unwrap(), 0x1000_0000);
    kernel.pump_ge(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.ge.list_status(next).unwrap(), ListStatus::Done);
    assert_eq!(kernel.ge.get_command(0x10).unwrap(), 0x1009_0000);
}

#[test]
fn ge_interrupt_can_temporarily_run_on_a_thread_blocked_in_draw_sync() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let cb = register(&mut kernel, &mut cpu, &mut memory, true);
    words(&mut memory, LIST, &[0x0f00_0000, 0x0c00_0000]);
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, LIST, cb, 0],
    );
    kernel.ge.update_stall(id, 0).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0xb287_bd61, &[0]);
    assert_eq!(cpu.pc, CALLBACK);
    assert!(
        kernel
            .threads()
            .any(|t| t.id == 1 && t.callback_wait.is_some())
    );
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(
        kernel.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(cpu.pc, ENTRY);
    assert!(kernel.ge.is_idle());
}

#[test]
fn ge_interrupt_can_temporarily_run_on_a_thread_blocked_in_list_sync() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let cb = register(&mut kernel, &mut cpu, &mut memory, true);
    words(&mut memory, LIST, &[0x0f00_0000, 0x0c00_0000]);
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, LIST, cb, 0],
    );
    kernel.ge.update_stall(id, 0).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x0344_4eb4, &[id, 0]);
    assert_eq!(cpu.pc, CALLBACK);
    assert!(
        kernel
            .threads()
            .any(|t| t.id == 1 && t.callback_wait.is_some())
    );
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(
        kernel.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(cpu.pc, ENTRY);
    assert!(kernel.ge.is_idle());
}

#[test]
fn reused_callback_slot_can_change_from_signal_only_to_finish_before_completion() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let cb = register(&mut kernel, &mut cpu, &mut memory, false);
    words(&mut memory, LIST, &[0x1008_0000, 0x0f00_002a, 0x0c00_0000]);
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, LIST, cb, 0],
    );
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x05db_22ce, &[cb]),
        0
    );
    let replacement = register(&mut kernel, &mut cpu, &mut memory, true);
    assert_eq!(replacement, cb);
    call(&mut kernel, &mut cpu, &mut memory, 0xe0d6_8148, &[id, 0]);
    assert_eq!(cpu.pc, CALLBACK);
    assert_eq!(&cpu.r[4..6], &[42, 77]);
    assert!(!kernel.ge.is_idle());
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert!(kernel.ge.is_idle());
    assert_eq!(kernel.ge.list_status(id).unwrap(), ListStatus::Done);
}

#[test]
fn invalid_enqueue_options_return_a_guest_error_without_leaving_work_queued() {
    let (mut kernel, mut cpu, mut memory) = setup();
    words(&mut memory, LIST, &[0x0f00_0000, 0x0c00_0000]);
    words(&mut memory, OPTIONS, &[16, 0, 256, CONTEXT]);
    let result = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, LIST, u32::MAX, OPTIONS],
    );
    assert_eq!(result, 0x8002_00d2);
    assert!(kernel.ge.is_idle());
    // A buffer crossing the end of RAM must fail before the context can be
    // written or a list ID consumed, just as the invalid depth above does.
    memory.fill(CONTEXT, 2048, 0x5a).unwrap();
    words(
        &mut memory,
        OPTIONS,
        &[16, CONTEXT, 32, psp::memory::USER_END - 32],
    );
    let result = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xab49_e76a,
        &[LIST, LIST, u32::MAX, OPTIONS],
    );
    assert_eq!(result, 0x8002_00d3);
    assert!(kernel.ge.is_idle());
    assert_eq!(memory.read(CONTEXT, 2048).unwrap(), &[0x5a; 2048]);
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xab49_e76a,
            &[LIST, LIST, u32::MAX, 0]
        ),
        0
    );
}
