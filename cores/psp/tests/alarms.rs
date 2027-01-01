use psp::kernel::{INTERRUPT_RETURN, Kernel, KernelError, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, Psp, StepOutcome};

#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

const ENTRY: u32 = 0x0880_4000;
const HANDLER: u32 = ENTRY + 0x220;
const OTHER: u32 = ENTRY + 0x300;
const DATA: u32 = ENTRY + 0x1000;
const STATUS: u32 = DATA + 0x100;
const OUT: u32 = DATA + 0x200;
const SET: u32 = 0x6652_b8ca;
const SET_CLOCK: u32 = 0xb2c2_5152;
const CANCEL: u32 = 0x7e65_b999;
const REFER: u32 = 0xdaa3_f564;
const UNKNOWN: u32 = 0x8002_019f;
const BAD_ADDRESS: u32 = 0x8002_00d3;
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
    memory.load(DATA, b"alarm waiter\0").unwrap();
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

fn alarm(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, delay: u32, common: u32) -> u32 {
    let id = call(k, c, m, SET, &[delay, HANDLER, common]);
    assert!((2..0x8000_0000).contains(&id), "{id:08x}");
    id
}

fn advance(k: &mut Kernel, micros: u32) {
    k.advance_cycles(
        micros
            .checked_mul(k.devices.cpu_clock_hz / 1_000_000)
            .unwrap(),
    );
}

fn words(m: &mut Memory, addr: u32, data: &[u32]) {
    let bytes: Vec<u8> = data.iter().flat_map(|word| word.to_le_bytes()).collect();
    m.load(addr, &bytes).unwrap();
}

fn clock(m: &Memory, addr: u32) -> u64 {
    u64::from_le_bytes(m.read_copy(addr, 8).unwrap().try_into().unwrap())
}

fn status(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> Vec<u8> {
    m.write_u32(STATUS, 20).unwrap();
    assert_eq!(call(k, c, m, REFER, &[id, STATUS]), 0);
    m.read_copy(STATUS, 20).unwrap()
}

fn install_handler(m: &mut Memory, address: u32, interval: u16) {
    words(
        m,
        address,
        &[
            0x8c88_0000, // lw t0, 0(a0)
            0x2508_0001, // addiu t0,t0,1
            0xac88_0000, // sw t0,0(a0)
            0xac9c_0004, // sw gp,4(a0)
            0xac9d_0008, // sw sp,8(a0)
            0xac9f_000c, // sw ra,12(a0)
            0x2402_0000 | u32::from(interval),
            0x03e0_0008,
            0,
        ],
    );
}

// Deliberately stops at the trampoline: the caller tests each actual ISR
// boundary, including immediately due catch-up events, without hiding them.
fn execute_handler(c: &mut Cpu, m: &mut Memory) {
    for _ in 0..64 {
        if c.pc == INTERRUPT_RETURN {
            return;
        }
        assert_eq!(c.step(m).unwrap(), StepOutcome::Executed);
    }
    panic!("guest alarm did not return: {:08x}", c.pc);
}

#[test]
fn real_uids_relative_clocks_and_twenty_byte_status_match_the_sdk_abi() {
    let (mut k, mut c, mut m) = setup();
    advance(&mut k, 234);
    let a = alarm(&mut k, &mut c, &mut m, 4166, OUT);
    let info = status(&mut k, &mut c, &mut m, a);
    assert_eq!(info.len(), 20);
    assert_eq!(u32::from_le_bytes(info[..4].try_into().unwrap()), 20);
    assert_eq!(clock(&m, STATUS + 4), 4400);
    assert_eq!(m.read_u32(STATUS + 12).unwrap(), HANDLER);
    assert_eq!(m.read_u32(STATUS + 16).unwrap(), OUT);
    // SceKernelSysClock has 4-byte alignment and is relative, not absolute.
    m.load(DATA + 4, &0x1_0000_0000u64.to_le_bytes()).unwrap();
    let b = call(&mut k, &mut c, &mut m, SET_CLOCK, &[DATA + 4, HANDLER, 0]);
    assert_ne!(a, b);
    status(&mut k, &mut c, &mut m, b);
    assert_eq!(clock(&m, STATUS + 4), 0x1_0000_0000 + 234);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[a]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[a]), UNKNOWN);
    for id in [0, a, 0xdead_beef] {
        assert_eq!(call(&mut k, &mut c, &mut m, REFER, &[id, STATUS]), UNKNOWN);
    }
}

#[test]
fn refer_copies_only_the_requested_prefix_and_invalid_output_is_atomic() {
    let (mut k, mut c, mut m) = setup();
    let id = alarm(&mut k, &mut c, &mut m, 0x10203, 0x9182_7364);
    let expected = status(&mut k, &mut c, &mut m, id);
    for size in 0..=21u32 {
        m.load(STATUS, &[0xa5; 28]).unwrap();
        m.write_u32(STATUS, size).unwrap();
        let before = m.read_copy(STATUS, 28).unwrap();
        assert_eq!(call(&mut k, &mut c, &mut m, REFER, &[id, STATUS]), 0);
        let n = size.min(20) as usize;
        let actual = m.read_copy(STATUS, 28).unwrap();
        assert_eq!(&actual[..n], &expected[..n], "size {size}");
        assert_eq!(&actual[n..], &before[n..], "tail at size {size}");
    }
    let boundary = 0x0a00_0000 - 8;
    m.load(boundary, &[0xaa; 8]).unwrap();
    m.write_u32(boundary, 20).unwrap();
    let before = m.read_copy(boundary, 8).unwrap();
    assert_eq!(
        call(&mut k, &mut c, &mut m, REFER, &[id, boundary]),
        BAD_ADDRESS
    );
    assert_eq!(m.read_copy(boundary, 8).unwrap(), before);
    assert_eq!(
        call(&mut k, &mut c, &mut m, REFER, &[id, STATUS + 1]),
        BAD_ADDRESS
    );
    assert_eq!(call(&mut k, &mut c, &mut m, REFER, &[id, 0]), BAD_ADDRESS);
    assert_eq!(status(&mut k, &mut c, &mut m, id), expected);
}

#[test]
fn invalid_handler_or_sysclock_does_not_allocate_or_mutate_output() {
    let (mut k, mut c, mut m) = setup();
    let first = alarm(&mut k, &mut c, &mut m, 1000, OUT);
    for handler in [0, HANDLER + 1, 0xdead_beec] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, SET, &[100, handler, OUT]),
            BAD_ADDRESS
        );
    }
    for pointer in [0, DATA + 1, 0x09ff_fffc, 0xffff_fffc] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, SET_CLOCK, &[pointer, HANDLER, OUT]),
            BAD_ADDRESS
        );
    }
    assert_eq!(alarm(&mut k, &mut c, &mut m, 1000, OUT), first + 1);
    for id in [0, 0xdead_beef] {
        assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), UNKNOWN);
    }
}

#[test]
fn guest_handler_receives_common_and_functional_registration_gp_on_an_irq_stack() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    c.r[28] = 0x0912_3400;
    let id = alarm(&mut k, &mut c, &mut m, 100, OUT);
    c.r[28] = 0x0923_4500;
    c.r[16] = 0x1234_5678;
    c.hi = 0xabcdef01;
    c.lo = 0x87654321;
    c.fpu.r = std::array::from_fn(|i| 0x7f80_0001 + i as u32);
    c.vfpu.registers = std::array::from_fn(|i| 0x3f00_0000 + i as u32);
    let saved = c.clone();
    advance(&mut k, 100);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, HANDLER);
    assert_eq!(&c.r[4..8], &[OUT, 0, 0, 0]);
    assert_eq!(
        (c.r[25], c.r[28], c.r[31]),
        (HANDLER, 0x0912_3400, INTERRUPT_RETURN)
    );
    let sp = c.r[29];
    assert_eq!(sp & 15, 0);
    assert_ne!(sp, saved.r[29]);
    m.check_range(sp - 4096, 4096 + 96).unwrap();
    execute_handler(&mut c, &mut m);
    assert_eq!(m.read_u32(OUT).unwrap(), 1);
    assert_eq!(m.read_u32(OUT + 4).unwrap(), 0x0912_3400);
    assert_eq!(m.read_u32(OUT + 8).unwrap(), sp);
    assert_eq!(m.read_u32(OUT + 12).unwrap(), INTERRUPT_RETURN);
    c.r[16] = 0;
    c.hi = 0;
    c.lo = 0;
    c.fpu.r.fill(0);
    c.vfpu.registers.fill(0);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(c.r, saved.r);
    assert_eq!(
        (c.hi, c.lo, c.pc, c.next_pc),
        (saved.hi, saved.lo, saved.pc, saved.next_pc)
    );
    assert_eq!(c.fpu, saved.fpu);
    assert_eq!(c.vfpu, saved.vfpu);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), UNKNOWN);
}

#[test]
fn positive_handler_results_use_previous_deadlines_and_zero_retires_the_uid() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 1000);
    let id = alarm(&mut k, &mut c, &mut m, 1000, OUT);
    advance(&mut k, 3200);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    // Functional late delivery catches up without silently dropping handlers.
    for _ in 0..3 {
        assert_eq!(c.pc, HANDLER);
        execute_handler(&mut c, &mut m);
        k.handle_interrupt_return(&mut c, &mut m).unwrap();
    }
    assert_eq!(c.pc, ENTRY);
    assert_eq!(m.read_u32(OUT).unwrap(), 3);
    status(&mut k, &mut c, &mut m, id);
    assert_eq!(clock(&m, STATUS + 4), 4000);
    install_handler(&mut m, HANDLER, 0);
    advance(&mut k, 799);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
    advance(&mut k, 1);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(m.read_u32(OUT).unwrap(), 4);
    assert_eq!(call(&mut k, &mut c, &mut m, REFER, &[id, STATUS]), UNKNOWN);
}

#[test]
fn hardware_frequency_case_executes_ten_guest_handlers_before_10200us() {
    for wide in [false, true] {
        let (mut k, mut c, mut m) = setup();
        install_handler(&mut m, HANDLER, 1000);
        let id = if wide {
            m.load(DATA + 4, &1000u64.to_le_bytes()).unwrap();
            call(&mut k, &mut c, &mut m, SET_CLOCK, &[DATA + 4, HANDLER, OUT])
        } else {
            alarm(&mut k, &mut c, &mut m, 1000, OUT)
        };
        call(&mut k, &mut c, &mut m, 0xcead_eb47, &[10200]);
        for _ in 0..10 {
            assert_eq!(c.pc, HANDLER);
            execute_handler(&mut c, &mut m);
            k.handle_interrupt_return(&mut c, &mut m).unwrap();
        }
        assert_eq!((k.clock_us, c.pc), (10200, ENTRY));
        assert_eq!(m.read_u32(OUT).unwrap(), 10);
        status(&mut k, &mut c, &mut m, id);
        assert_eq!(clock(&m, STATUS + 4), 11000);
        assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0);
    }
}

#[test]
fn masked_pending_cancel_preserves_neighbors_and_never_dispatches_stale_events() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    k.interrupts_enabled = false;
    let mut ids = Vec::new();
    for n in 0..3 {
        ids.push(alarm(&mut k, &mut c, &mut m, 100 + n * 100, OUT + n * 16));
    }
    advance(&mut k, 500);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[ids[1]]), 0);
    let replacement = alarm(&mut k, &mut c, &mut m, 1000, OUT + 16);
    assert_ne!(ids[1], replacement);
    k.interrupts_enabled = true;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!((c.pc, c.r[4]), (HANDLER, OUT));
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!((c.pc, c.r[4]), (HANDLER, OUT + 32));
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
    assert_eq!(m.read_u32(OUT + 16).unwrap(), 0);
    advance(&mut k, 1000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!((c.pc, c.r[4]), (HANDLER, OUT + 16));
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
}

#[test]
fn cancelling_a_running_alarm_cannot_resurrect_it_from_its_old_positive_return() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 100);
    let id = alarm(&mut k, &mut c, &mut m, 0, OUT);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    execute_handler(&mut c, &mut m);
    assert_eq!(c.r[2], 100);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0);
    c.r[2] = 100;
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    advance(&mut k, 1000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
    assert_eq!(m.read_u32(OUT).unwrap(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), UNKNOWN);
}

#[test]
fn unverified_negative_return_is_explicit_and_preserves_the_irq_frame() {
    let (mut k, mut c, mut m) = setup();
    let id = alarm(&mut k, &mut c, &mut m, 0, OUT);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    c.r[2] = u32::MAX;
    c.jump(INTERRUPT_RETURN);
    let before = status(&mut k, &mut c, &mut m, id);
    c.r[2] = u32::MAX;
    assert!(matches!(
        k.handle_interrupt_return(&mut c, &mut m),
        Err(KernelError::State(
            "negative alarm handler interval is unverified"
        ))
    ));
    assert_eq!(c.pc, INTERRUPT_RETURN);
    assert_eq!(status(&mut k, &mut c, &mut m, id), before);
    c.r[2] = 0;
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
}

#[test]
fn alarm_and_vtimer_pending_events_dispatch_in_absolute_deadline_order() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    words(&mut m, OTHER, &[0x2402_0000, 0x03e0_0008, 0]);
    k.interrupts_enabled = false;
    let timer = call(&mut k, &mut c, &mut m, 0x20ff_f560, &[DATA, 0]);
    m.load(DATA + 4, &100u64.to_le_bytes()).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            0xd8b2_99ae,
            &[timer, DATA + 4, OTHER, OUT]
        ),
        0
    );
    call(&mut k, &mut c, &mut m, 0xc68d_9437, &[timer]);
    alarm(&mut k, &mut c, &mut m, 200, OUT);
    advance(&mut k, 500);
    k.interrupts_enabled = true;
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!((c.pc, c.r[4]), (OTHER, timer));
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!((c.pc, c.r[4]), (HANDLER, OUT));
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, ENTRY);
}

#[test]
fn at_least_1024_real_alarm_uids_exist_and_the_functional_limit_is_bounded() {
    let (mut k, mut c, mut m) = setup();
    let mut ids = std::collections::BTreeSet::new();
    for n in 0..4096 {
        let id = alarm(&mut k, &mut c, &mut m, 100000 + n, 0);
        assert!(ids.insert(id));
    }
    assert_eq!(
        call(&mut k, &mut c, &mut m, SET, &[100000, HANDLER, 0]),
        0x8002_0190
    );
    let id = ids.pop_first().unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0);
    assert!(!ids.contains(&alarm(&mut k, &mut c, &mut m, 100000, 0)));
}

#[test]
fn exiting_the_last_thread_does_not_run_a_future_alarm() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    alarm(&mut k, &mut c, &mut m, 1000, OUT);
    c.r[2] = 23;
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.exit_status, Some(23));
    assert_eq!(k.clock_us, 0);
    assert_ne!(c.pc, HANDLER);
    assert_eq!(m.read_u32(OUT).unwrap(), 0);
}

#[test]
fn alarm_irq_defers_ready_thread_preemption_and_rejects_blocking_without_mutation() {
    let (mut k, mut c, mut m) = setup();
    let sema = call(&mut k, &mut c, &mut m, 0xd6da_4ba1, &[DATA, 0, 0, 1, 0]);
    let worker = call(
        &mut k,
        &mut c,
        &mut m,
        0x446d_8de6,
        &[DATA, OTHER, 0x10, 0x4000, 0, 0],
    );
    call(&mut k, &mut c, &mut m, 0xf475_845d, &[worker, 0, 0]);
    assert_eq!(k.current_thread(), worker);
    c.jump(OTHER + 0x40);
    c.r[16] = 0x1122_3344;
    call(&mut k, &mut c, &mut m, 0x4e3a_1105, &[sema, 1, 0]);
    assert_eq!(k.current_thread(), 1);
    alarm(&mut k, &mut c, &mut m, 100, OUT);
    advance(&mut k, 100);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, HANDLER);
    c.jump(HANDLER + 0x20);
    c.r[16] = 0x5566_7788;
    let now = k.clock_us;
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0xcead_eb47, &[10000]),
        0x8002_0064
    );
    assert_eq!(k.clock_us, now);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Running
    );
    assert_eq!(call(&mut k, &mut c, &mut m, 0x3f53_e640, &[sema, 1]), 0);
    assert_eq!(
        k.threads().find(|t| t.id == worker).unwrap().state,
        ThreadState::Ready
    );
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        (c.pc, c.r[16], c.r[31]),
        (HANDLER + 0x20, 0x5566_7788, INTERRUPT_RETURN)
    );
    c.r[2] = 0;
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), worker);
    assert_eq!((c.pc, c.r[16], c.r[2]), (OTHER + 0x40, 0x1122_3344, 0));
}

#[test]
fn alarm_restores_the_interrupted_delay_slot_and_clears_the_ll_reservation() {
    let (mut k, mut c, mut m) = setup();
    install_handler(&mut m, HANDLER, 0);
    alarm(&mut k, &mut c, &mut m, 100, OUT);
    words(
        &mut m,
        ENTRY,
        &[
            (0x30 << 26) | (4 << 21) | (8 << 16), // ll t0,0(a0)
            (4 << 26) | 3,                        // beq zero,zero,ENTRY+0x14
            (0x38 << 26) | (4 << 21) | (8 << 16), // sc t0,0(a0) in delay slot
        ],
    );
    c.r[4] = OUT + 0x80;
    m.write_u32(c.r[4], 7).unwrap();
    c.step(&mut m).unwrap();
    c.r[8] = 99;
    c.step(&mut m).unwrap();
    assert!(c.in_delay_slot());
    advance(&mut k, 100);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    execute_handler(&mut c, &mut m);
    k.handle_interrupt_return(&mut c, &mut m).unwrap();
    assert_eq!(
        (c.pc, c.next_pc, c.in_delay_slot()),
        (ENTRY + 8, ENTRY + 0x14, true)
    );
    c.step(&mut m).unwrap();
    assert_eq!(c.r[8], 0);
    assert_eq!(m.read_u32(OUT + 0x80).unwrap(), 7);
    assert_eq!(c.pc, ENTRY + 0x14);
}

fn machine() -> Psp {
    let mut bytes = image(ENTRY, false, "alarm", None, 0xd632_acdb);
    word(&mut bytes, 0x16c, ENTRY + 0x100);
    word(&mut bytes, 0x170, ENTRY + 0x114);
    word(&mut bytes, 0x200, ENTRY + 0x130);
    bytes[0x208] = 5;
    half(&mut bytes, 0x20a, 5);
    word(&mut bytes, 0x20c, ENTRY + 0x170);
    word(&mut bytes, 0x210, STUB);
    bytes[0x230..0x241].copy_from_slice(b"ThreadManForUser\0");
    for (i, nid) in [SET, 0xd6da_4ba1, 0x4e3a_1105, 0x3f53_e640, 0xcead_eb47]
        .into_iter()
        .enumerate()
    {
        word(&mut bytes, 0x270 + i * 4, nid);
    }
    Psp::boot_elf(&bytes).unwrap()
}

fn guest_call(p: &mut Psp, index: u32, args: &[u32]) -> u32 {
    let c = p.cpu_mut();
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    c.r[31] = RETURN;
    c.jump(STUB + index * 8);
    for _ in 0..256 {
        p.step().unwrap();
        if p.cpu().pc == RETURN {
            return p.cpu().r[2];
        }
    }
    panic!("alarm syscall did not return: {:08x}", p.cpu().pc);
}

#[test]
fn actual_guest_alarm_signals_a_semaphore_and_wakes_the_only_waiting_thread() {
    let mut p = machine();
    p.memory_mut().load(DATA, b"alarm semaphore\0").unwrap();
    let sema = guest_call(&mut p, 1, &[DATA, 0, 0, 1, 0]);
    p.memory_mut().write_u32(OUT + 16, sema).unwrap();
    words(
        p.memory_mut(),
        HANDLER,
        &[
            0x27bd_fff0,
            0xafbf_000c, // preserve IRQ return address
            0x8c88_0000,
            0x2508_0001,
            0xac88_0000, // ++common[0]
            0xac9c_0004, // capture handler module GP
            0x8c84_0010,
            0x2405_0001, // SignalSema(common[4],1)
            (3 << 26) | ((STUB + 3 * 8) >> 2 & 0x03ff_ffff),
            0,
            0x2402_0000,
            0x8fbf_000c,
            0x27bd_0010,
            0x03e0_0008,
            0,
        ],
    );
    p.cpu_mut().r[28] = 0x0912_3450;
    let id = guest_call(&mut p, 0, &[4166, HANDLER, OUT]);
    assert!(id < 0x8000_0000);
    p.cpu_mut().r[16] = 0x1234_5678;
    let sp = p.cpu().r[29];
    assert_eq!(guest_call(&mut p, 2, &[sema, 1, 0]), 0);
    assert_eq!(p.memory().read_u32(OUT).unwrap(), 1);
    assert_eq!(p.memory().read_u32(OUT + 4).unwrap(), ENTRY + 0x150);
    assert_eq!(
        (p.cpu().pc, p.cpu().r[16], p.cpu().r[28], p.cpu().r[29]),
        (RETURN, 0x1234_5678, 0x0912_3450, sp)
    );
    let k = p.kernel().unwrap();
    assert!(k.clock_us >= 4166);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(k.threads().next().unwrap().state, ThreadState::Running);
    assert_eq!(k.calls().iter().filter(|c| c.nid == 0x3f53_e640).count(), 1);
}
