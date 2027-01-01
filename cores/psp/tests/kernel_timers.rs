use psp::kernel::{INTERRUPT_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, StepOutcome};

const ENTRY: u32 = 0x0880_4000;
const HANDLER: u32 = ENTRY + 0x100;
const REPLACEMENT: u32 = ENTRY + 0x200;
const DATA: u32 = ENTRY + 0x1000;
const SCHEDULE: u32 = DATA + 0x84;
const STATUS: u32 = DATA + 0x100;
const OUT: u32 = DATA + 0x200;
const CREATE: u32 = 0x20ff_f560;
const START: u32 = 0xc68d_9437;
const STOP: u32 = 0xd0ae_ee87;
const SET_HANDLER: u32 = 0xd8b2_99ae;
const SET_HANDLER_WIDE: u32 = 0x53b0_0e9a;
const CANCEL: u32 = 0xd2d6_15ef;
const DELETE: u32 = 0x328f_9e52;

#[test]
fn exiting_the_last_thread_does_not_advance_to_or_execute_a_future_timer() {
    let (mut kernel, mut cpu, mut memory) = setup();
    let id = create(&mut kernel, &mut cpu, &mut memory);
    arm(
        &mut kernel,
        &mut cpu,
        &mut memory,
        id,
        true,
        1_000_000,
        (HANDLER, 0),
    );
    call(&mut kernel, &mut cpu, &mut memory, START, &[id]);
    cpu.r[2] = 23;
    kernel.handle_return(&mut cpu, &mut memory).unwrap();
    assert_eq!(kernel.exit_status, Some(23));
    assert_eq!(kernel.clock_us, 0);
    assert_ne!(cpu.pc, HANDLER);
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x4000,
            flags: 7,
        }],
        ENTRY + 0x3000,
    )
    .unwrap();
    memory.load(DATA, b"timer\0").unwrap();
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "ThreadManForUser".into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

fn create(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    let id = call(k, c, m, CREATE, &[DATA, 0]);
    assert!(id < 0x8000_0000);
    id
}

fn arm(
    k: &mut Kernel,
    c: &mut Cpu,
    m: &mut Memory,
    id: u32,
    wide: bool,
    scheduled: u64,
    callback: (u32, u32),
) {
    let (handler, common) = callback;
    let result = if wide {
        call(
            k,
            c,
            m,
            SET_HANDLER_WIDE,
            &[
                id,
                0xdead_beef,
                scheduled as u32,
                (scheduled >> 32) as u32,
                handler,
                common,
            ],
        )
    } else {
        m.load(SCHEDULE, &scheduled.to_le_bytes()).unwrap();
        call(k, c, m, SET_HANDLER, &[id, SCHEDULE, handler, common])
    };
    assert_eq!(result, 0);
}

fn advance(k: &mut Kernel, micros: u32) {
    let cycles = micros
        .checked_mul(k.devices.cpu_clock_hz / 1_000_000)
        .unwrap();
    k.advance_cycles(cycles);
}

fn clock(m: &Memory, address: u32) -> u64 {
    u64::from(m.read_u32(address).unwrap()) | (u64::from(m.read_u32(address + 4).unwrap()) << 32)
}

fn status(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> Vec<u8> {
    m.write_u32(STATUS, 72).unwrap();
    assert_eq!(call(k, c, m, 0x5f32_beaa, &[id, STATUS]), 0);
    m.read_copy(STATUS, 72).unwrap()
}

fn instruction(op: u32, base: u32, register: u32, offset: u32) -> u32 {
    (op << 26) | (base << 21) | (register << 16) | offset
}

fn install_handler(m: &mut Memory, address: u32, result: u16) {
    // The guest dereferences both SysClock pointers and records the entry ABI
    // through a3, then returns a real periodic interval in v0.
    let words = [
        instruction(0x2b, 7, 4, 0),
        instruction(0x23, 5, 8, 0),
        instruction(0x2b, 7, 8, 4),
        instruction(0x23, 5, 8, 4),
        instruction(0x2b, 7, 8, 8),
        instruction(0x23, 6, 8, 0),
        instruction(0x2b, 7, 8, 12),
        instruction(0x23, 6, 8, 4),
        instruction(0x2b, 7, 8, 16),
        instruction(0x2b, 7, 28, 20),
        instruction(0x2b, 7, 29, 24),
        instruction(0x2b, 7, 31, 28),
        instruction(9, 0, 2, u32::from(result)),
        0x03e0_0008,
        0,
    ];
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    m.load(address, &bytes).unwrap();
}

fn execute_handler(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) {
    for _ in 0..64 {
        if c.pc == INTERRUPT_RETURN {
            k.handle_interrupt_return(c, m).unwrap();
            return;
        }
        assert_eq!(c.step(m).unwrap(), StepOutcome::Executed);
        k.advance_cycles(1);
    }
    panic!("timer guest handler did not return: {:#x}", c.pc);
}

#[test]
fn both_timer_handler_variants_receive_clock_pointers_and_restore_gp_and_stack() {
    for wide in [false, true] {
        let (mut k, mut c, mut m) = setup();
        install_handler(&mut m, HANDLER, 0);
        let id = create(&mut k, &mut c, &mut m);
        let timer_time = 0x1_0000_0000u64;
        call(&mut k, &mut c, &mut m, 0xfb64_25c3, &[id, 0, 400, 1]);
        let registered_gp = ENTRY + 0x2400;
        c.r[28] = registered_gp;
        arm(
            &mut k,
            &mut c,
            &mut m,
            id,
            wide,
            timer_time + 500,
            (HANDLER, OUT),
        );
        assert_eq!(call(&mut k, &mut c, &mut m, START, &[id]), 0);
        c.jump(ENTRY + 0x80);
        c.r[16] = 0x1234_5678;
        c.r[28] = ENTRY + 0x2800;
        let original = c.clone();
        advance(&mut k, 150);
        k.poll_scheduler(&mut c, &mut m).unwrap();
        assert_eq!(c.pc, HANDLER);
        assert_eq!(c.r[4], id);
        assert_eq!(clock(&m, c.r[5]), timer_time + 500);
        assert_eq!(clock(&m, c.r[6]), timer_time + 550);
        assert_eq!(c.r[7], OUT);
        assert_eq!(c.r[28], registered_gp);
        assert_eq!(c.r[31], INTERRUPT_RETURN);
        let irq_stack = c.r[29];
        assert_eq!(irq_stack & 15, 0);
        let thread_stack = k.threads().find(|thread| thread.id == 1).unwrap().stack;
        assert!(
            !(thread_stack.address..thread_stack.address + thread_stack.size).contains(&irq_stack)
        );
        assert!(m.check_range(irq_stack, 96).is_ok());
        execute_handler(&mut k, &mut c, &mut m);
        assert_eq!(m.read_u32(OUT).unwrap(), id);
        assert_eq!(clock(&m, OUT + 4), timer_time + 500);
        assert_eq!(clock(&m, OUT + 12), timer_time + 550);
        assert_eq!(m.read_u32(OUT + 20).unwrap(), registered_gp);
        assert_eq!(m.read_u32(OUT + 24).unwrap(), irq_stack);
        assert_eq!(m.read_u32(OUT + 28).unwrap(), INTERRUPT_RETURN);
        assert_eq!(c.pc, original.pc);
        assert_eq!(c.r, original.r);
        let info = status(&mut k, &mut c, &mut m, id);
        assert_eq!(u32::from_le_bytes(info[36..40].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(info[64..68].try_into().unwrap()), 0);
        advance(&mut k, 1000);
        k.poll_scheduler(&mut c, &mut m).unwrap();
        assert_eq!(c.pc, original.pc);
    }
}

#[test]
fn periodic_timer_uses_previous_schedule_even_when_the_first_dispatch_was_late() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 1000);
    let id = create(&mut k, &mut c, &mut m);
    arm(&mut k, &mut c, &mut m, id, true, 100, (HANDLER, OUT));
    call(&mut k, &mut c, &mut m, START, &[id]);
    advance(&mut k, 150);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    execute_handler(&mut k, &mut c, &mut m);
    assert_eq!(clock(&m, OUT + 4), 100);
    assert_eq!(clock(&m, OUT + 12), 150);
    install_handler(&mut m, HANDLER, 0);
    advance(&mut k, 949);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
    advance(&mut k, 1);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, HANDLER);
    execute_handler(&mut k, &mut c, &mut m);
    assert_eq!(clock(&m, OUT + 4), 1100);
    assert_eq!(clock(&m, OUT + 12), 1100);
    advance(&mut k, 2000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
}

#[test]
fn masked_timer_captures_actual_time_at_dispatch_instead_of_when_it_became_due() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    let id = create(&mut k, &mut c, &mut m);
    arm(&mut k, &mut c, &mut m, id, false, 100, (HANDLER, OUT));
    call(&mut k, &mut c, &mut m, START, &[id]);
    k.interrupts_enabled = false;
    advance(&mut k, 100);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
    advance(&mut k, 500);
    k.interrupts_enabled = true;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, HANDLER);
    execute_handler(&mut k, &mut c, &mut m);
    assert_eq!(clock(&m, OUT + 4), 100);
    assert_eq!(clock(&m, OUT + 12), 600);
    assert_eq!(c.pc, ENTRY);
}

#[test]
fn replacing_or_removing_a_masked_pending_timer_keeps_its_neighbors_valid() {
    for action in [CANCEL, STOP, DELETE, SET_HANDLER, SET_HANDLER_WIDE] {
        let (mut k, mut c, mut m) = setup();
        install_handler(&mut m, HANDLER, 0);
        install_handler(&mut m, REPLACEMENT, 0);
        let mut ids = Vec::new();
        for index in 0..3 {
            let id = create(&mut k, &mut c, &mut m);
            arm(
                &mut k,
                &mut c,
                &mut m,
                id,
                true,
                (index + 1) * 100,
                (HANDLER, OUT + index as u32 * 32),
            );
            call(&mut k, &mut c, &mut m, START, &[id]);
            ids.push(id);
        }
        k.interrupts_enabled = false;
        advance(&mut k, 500);
        if matches!(action, SET_HANDLER | SET_HANDLER_WIDE) {
            arm(
                &mut k,
                &mut c,
                &mut m,
                ids[1],
                action == SET_HANDLER_WIDE,
                1000,
                (REPLACEMENT, OUT + 32),
            );
        } else {
            assert_eq!(
                call(&mut k, &mut c, &mut m, action, &[ids[1]]),
                u32::from(action == STOP)
            );
        }
        k.interrupts_enabled = true;
        k.poll_scheduler(&mut c, &mut m).unwrap();
        assert_eq!((c.pc, c.r[4]), (HANDLER, ids[0]));
        execute_handler(&mut k, &mut c, &mut m);
        assert_eq!((c.pc, c.r[4]), (HANDLER, ids[2]));
        execute_handler(&mut k, &mut c, &mut m);
        assert_eq!(c.pc, ENTRY);
        assert_eq!(m.read_u32(OUT + 32).unwrap(), 0);
        advance(&mut k, 500);
        k.poll_scheduler(&mut c, &mut m).unwrap();
        if matches!(action, SET_HANDLER | SET_HANDLER_WIDE) {
            assert_eq!((c.pc, c.r[4]), (REPLACEMENT, ids[1]));
            execute_handler(&mut k, &mut c, &mut m);
            assert_eq!(clock(&m, OUT + 36), 1000);
        }
        assert_eq!(c.pc, ENTRY);
    }
}

#[test]
fn a_running_timer_rejects_self_mutation_and_irq_forbids_create_or_delete() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    let id = create(&mut k, &mut c, &mut m);
    arm(&mut k, &mut c, &mut m, id, true, 100, (HANDLER, OUT));
    call(&mut k, &mut c, &mut m, START, &[id]);
    advance(&mut k, 100);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    let arguments: [u32; 4] = c.r[4..8].try_into().unwrap();
    let before = status(&mut k, &mut c, &mut m, id);
    for nid in [START, STOP, SET_HANDLER, SET_HANDLER_WIDE, CANCEL] {
        assert_eq!(call(&mut k, &mut c, &mut m, nid, &[id]), 0x8002_01bf);
        assert_eq!(c.pc, HANDLER);
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, CREATE, &[DATA, 0]),
        0x8002_0064
    );
    assert_eq!(call(&mut k, &mut c, &mut m, DELETE, &[id]), 0x8002_0064);
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0xfb64_25c3, &[id, 0, 999, 0]),
        u32::MAX
    );
    assert_eq!(c.r[3], u32::MAX);
    assert_eq!(status(&mut k, &mut c, &mut m, id), before);
    c.r[4..8].copy_from_slice(&arguments);
    execute_handler(&mut k, &mut c, &mut m);
    assert_eq!(m.read_u32(OUT).unwrap(), id);
    assert_eq!(c.pc, ENTRY);
}

#[test]
fn idle_scheduler_runs_a_due_timer_before_the_only_threads_delay_expires() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    let id = create(&mut k, &mut c, &mut m);
    arm(&mut k, &mut c, &mut m, id, true, 100, (HANDLER, OUT));
    call(&mut k, &mut c, &mut m, START, &[id]);
    c.jump(ENTRY + 0x80);
    let stack = c.r[29];
    call(&mut k, &mut c, &mut m, 0xcead_eb47, &[10000]);
    assert_eq!(k.clock_us, 100);
    assert_eq!(c.pc, HANDLER);
    assert_eq!(
        k.threads()
            .find(|thread| thread.id == 1)
            .unwrap()
            .callback_wait,
        Some(ThreadState::Delayed(10000))
    );
    execute_handler(&mut k, &mut c, &mut m);
    assert_eq!(m.read_u32(OUT).unwrap(), id);
    assert_eq!(clock(&m, OUT + 12), 100);
    assert_eq!(k.clock_us, 10000);
    assert_eq!(c.pc, ENTRY + 0x80);
    assert_eq!(c.r[29], stack);
    assert_eq!(c.r[2], 0);
    assert_eq!(
        k.threads().find(|thread| thread.id == 1).unwrap().state,
        ThreadState::Running
    );
}
