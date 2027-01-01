//! Real R3000A import thunks and guest children of a physical VBlank IRQ.
use ps2::{
    Memory,
    iop::{Bus, Exception},
    iop_bios::{Bios, NativeCall, Step},
    iop_heap::SharedSysmem,
    iop_kernel::{self as k, ThreadConfig, ThreadId, ThreadState},
};
const MAIN: u32 = 0x1000;
const EARLY: u32 = 0x2000;
const LATE: u32 = 0x2200;
const OUT: u32 = 0x5000;
const LOG: u32 = 0x5400;
const PARAMS: u32 = 0x5800;
const STATUS: u32 = 0x5900;
const GP: u32 = 0x1234_5678;
const SENTINEL: u32 = 0xfeed_cafe;
fn imm(op: u32, rs: u32, rt: u32, value: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(value)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(pc: u32) -> u32 {
    0x0c000000 | (pc >> 2)
}
fn mfc0(rt: u32, rd: u32) -> u32 {
    0x40000000 | rt << 16 | rd << 11
}
fn put(m: &mut Memory, a: u32, words: &[u32]) {
    for (i, &w) in words.iter().enumerate() {
        m.write_u32(0x1c000000 | (a + i as u32 * 4), w).unwrap();
    }
}
fn get(m: &Memory, a: u32) -> u32 {
    m.read_u32(0x1c000000 | a).unwrap()
}
fn setup() -> (Memory, Bios) {
    let mut m = Memory::new();
    let b = Bios::new(&mut m, SharedSysmem::default()).unwrap();
    put(&mut m, OUT, &[SENTINEL; 16]);
    put(&mut m, LOG, &[SENTINEL; 16]);
    (m, b)
}
fn native(b: &Bios, name: [u8; 8], ordinal: u16) -> u32 {
    b.native_target(name, ordinal).unwrap()
}
fn start(m: &mut Memory, b: &mut Bios, words: &[u32]) -> ThreadId {
    put(m, MAIN, words);
    let id = b
        .create_thread(
            m,
            ThreadConfig {
                entry: MAIN,
                gp: GP,
                stack_base: 0,
                stack_size: 0x400,
                priority: 32,
                attr: k::TH_C,
                option: 0,
            },
        )
        .unwrap();
    b.start_thread(id, 0).unwrap();
    id
}
fn until_call(m: &mut Memory, b: &mut Bios, name: [u8; 8], ordinal: u16) {
    for _ in 0..300 {
        if b.step(m).unwrap().native_call
            == Some(NativeCall {
                library: name,
                ordinal,
            })
        {
            return;
        }
    }
    panic!("guest import not reached {name:?}:{ordinal}");
}
fn finish(m: &mut Memory, b: &mut Bios, id: ThreadId) {
    for _ in 0..500 {
        if b.kernel().thread_status(id).is_err() {
            return;
        }
        b.step(m).unwrap();
    }
    panic!("guest thread did not return");
}
fn edge(m: &mut Memory, b: &mut Bios, high: bool) -> Vec<Step> {
    m.iop_blank(true, high);
    let first = b.step(m).unwrap();
    assert_eq!(first.interrupt, Some(if high { 0 } else { 11 }));
    assert_eq!(
        first.instruction.unwrap().exception,
        Some(Exception::Interrupt)
    );
    let mut trace = vec![first];
    for _ in 0..500 {
        if !b.in_interrupt() {
            assert_eq!(
                trace
                    .iter()
                    .filter(|s| s
                        .instruction
                        .is_some_and(|i| i.instruction == Some(0x42000010)))
                    .count(),
                1,
                "native-only and guest-child chains both execute one real outer RFE"
            );
            return trace;
        }
        trace.push(b.step(m).unwrap());
    }
    panic!("Vblank IRQ did not return");
}
fn register(b: &Bios, edge: u16, priority: u16, handler: u16, argument: u16) -> [u32; 6] {
    [
        imm(9, 0, 4, edge),
        imm(9, 0, 5, priority),
        imm(9, 0, 6, handler),
        imm(9, 0, 7, argument),
        jal(native(b, *b"vblank\0\0", 8)),
        0,
    ]
}

#[test]
fn real_child_callbacks_surround_event_grant_without_resuming_waiter_or_rfe_between_them() {
    let (mut m, mut b) = setup();
    put(
        &mut m,
        EARLY,
        &[
            imm(9, 0, 8, 0x11),
            imm(0x2b, 4, 8, 0),
            imm(0x2b, 4, 28, 4),
            8 << 21 | 0x11, // MTHI t0: real child clobbers HI/LO.
            8 << 21 | 0x13,
            mfc0(9, 12),
            0,
            imm(0x2b, 4, 9, 8),
            0x03e00008,
            imm(9, 0, 2, 1),
        ],
    );
    put(
        &mut m,
        LATE,
        &[
            mov(17, 31),
            imm(0x23, 0, 4, PARAMS as u16),
            0,
            imm(9, 0, 5, STATUS as u16),
            jal(native(&b, *b"thbase\0\0", 23)),
            0,
            imm(0x23, 0, 8, OUT as u16),
            0,
            imm(0x2b, 0, 8, (LOG + 0x20) as u16),
            mfc0(9, 12),
            0,
            imm(0x2b, 0, 9, (LOG + 0x24) as u16),
            17 << 21 | 8,
            imm(9, 0, 2, 1),
        ],
    );
    let mut code = vec![mov(16, 31)];
    code.extend(register(&b, 1, 16, EARLY as u16, LOG as u16));
    code.extend(register(&b, 1, 200, LATE as u16, (LOG + 0x20) as u16));
    code.extend([
        jal(native(&b, *b"intrman\0", 9)),
        0,
        imm(9, 0, 8, 0x1111),
        8 << 21 | 0x11,
        imm(9, 0, 8, 0x2222),
        8 << 21 | 0x13,
        jal(native(&b, *b"vblank\0\0", 5)),
        imm(9, 0, 2, 0x77),
        imm(0x2b, 0, 2, OUT as u16),
        imm(0x23, 0, 8, LOG as u16),
        0,
        imm(0x2b, 0, 8, (OUT + 4) as u16),
        mfc0(8, 12),
        0,
        imm(0x2b, 0, 8, (OUT + 8) as u16),
        9 << 11 | 0x10, // MFHI t1 / MFLO t2.
        10 << 11 | 0x12,
        imm(0x2b, 0, 9, (OUT + 12) as u16),
        imm(0x2b, 0, 10, (OUT + 16) as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = start(&mut m, &mut b, &code);
    put(&mut m, PARAMS, &[id]);
    until_call(&mut m, &mut b, *b"vblank\0\0", 5);
    assert!(matches!(
        b.kernel().thread_status(id).unwrap().state,
        ThreadState::Waiting(_)
    ));
    edge(&mut m, &mut b, true);
    assert_eq!(get(&m, OUT), SENTINEL);
    assert!(matches!(
        b.kernel().thread_status(id).unwrap().state,
        ThreadState::Waiting(_)
    ));
    let trace = edge(&mut m, &mut b, false);
    assert_eq!(
        trace
            .iter()
            .filter(|s| s
                .instruction
                .is_some_and(|i| i.instruction == Some(0x42000010)))
            .count(),
        1,
        "one outer RFE for both real children"
    );
    assert!(
        trace
            .iter()
            .any(|s| s.instruction.is_some_and(|i| i.pc == EARLY))
    );
    assert!(
        trace
            .iter()
            .any(|s| s.instruction.is_some_and(|i| i.pc == LATE))
    );
    assert_eq!(get(&m, LOG), 0x11);
    assert_eq!(get(&m, LOG + 4), GP);
    assert_eq!(get(&m, LOG + 8) & 1, 0);
    assert_eq!(
        get(&m, LOG + 0x24) & 1,
        0,
        "late child still has IRQ status, not post-RFE status"
    );
    assert_eq!(
        get(&m, STATUS + 8),
        k::THS_READY,
        "priority200 child observes the builtin128 grant"
    );
    assert_eq!(
        get(&m, LOG + 0x20),
        SENTINEL,
        "ready waiter has not yet executed its caller store"
    );
    assert_ne!(m.iop_hardware.interrupt_mask & (1 << 11), 0);
    finish(&mut m, &mut b, id);
    assert_eq!(
        get(&m, OUT),
        0x77,
        "void wait restores actual caller v0 after Kernel completion"
    );
    assert_eq!(get(&m, OUT + 4), 0x11);
    assert_eq!(
        get(&m, OUT + 8) & 1,
        1,
        "single exception push/pop restores caller IE"
    );
    assert_eq!((get(&m, OUT + 12), get(&m, OUT + 16)), (0x1111, 0x2222));
}

#[test]
fn guest_level_wait_after_end_returns_but_a_second_end_pulse_requires_a_new_physical_edge() {
    let (mut m, mut b) = setup();
    let wait_end = native(&b, *b"vblank\0\0", 5);
    let wait_level = native(&b, *b"vblank\0\0", 7);
    let code = [
        mov(16, 31),
        jal(native(&b, *b"intrman\0", 9)),
        0,
        jal(wait_end),
        0,
        jal(wait_level),
        0,
        imm(9, 0, 8, 1),
        imm(0x2b, 0, 8, OUT as u16),
        jal(wait_end),
        0,
        imm(9, 0, 8, 2),
        imm(0x2b, 0, 8, OUT as u16),
        16 << 21 | 8,
        0,
    ];
    let id = start(&mut m, &mut b, &code);
    until_call(&mut m, &mut b, *b"vblank\0\0", 5);
    edge(&mut m, &mut b, true);
    edge(&mut m, &mut b, false);
    until_call(&mut m, &mut b, *b"vblank\0\0", 7);
    until_call(&mut m, &mut b, *b"vblank\0\0", 5);
    assert_eq!(get(&m, OUT), 1);
    assert!(matches!(
        b.kernel().thread_status(id).unwrap().state,
        ThreadState::Waiting(_)
    ));
    for _ in 0..8 {
        b.step(&mut m).unwrap();
    }
    assert_eq!(
        get(&m, OUT),
        1,
        "no wall-clock timeout or previous end event"
    );
    edge(&mut m, &mut b, true);
    assert_eq!(get(&m, OUT), 1);
    edge(&mut m, &mut b, false);
    finish(&mut m, &mut b, id);
    assert_eq!(get(&m, OUT), 2);
}

#[test]
fn system_status_is_a_real_guest_event_and_first_start_sets_it_before_priority16_callback() {
    let (mut m, mut b) = setup();
    let system = native(&b, *b"thbase\0\0", 41);
    let refer = native(&b, *b"thevent\0", 14);
    let wait = native(&b, *b"thevent\0", 10);
    put(
        &mut m,
        EARLY,
        &[
            mov(17, 31),
            jal(system),
            0,
            mov(4, 2),
            imm(9, 0, 5, STATUS as u16),
            jal(refer),
            0,
            17 << 21 | 8,
            imm(9, 0, 2, 1),
        ],
    );
    let mut code = vec![mov(16, 31)];
    code.extend(register(&b, 0, 16, EARLY as u16, 0));
    code.extend([
        jal(native(&b, *b"intrman\0", 9)),
        0,
        jal(system),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        mov(4, 2),
        imm(9, 0, 5, 0x200),
        imm(9, 0, 6, 0),
        imm(9, 0, 7, PARAMS as u16),
        jal(wait),
        0,
        imm(0x2b, 0, 2, (OUT + 4) as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = start(&mut m, &mut b, &code);
    until_call(&mut m, &mut b, *b"thevent\0", 10);
    let event_id = get(&m, OUT);
    assert_eq!(b.kernel().event_status(event_id).unwrap().attr, k::EA_MULTI);
    assert_eq!(
        b.kernel().event_status(event_id).unwrap().current & 0x200,
        0
    );
    edge(&mut m, &mut b, true);
    assert_ne!(
        get(&m, STATUS + 12) & 0x200,
        0,
        "priority16 child sees SystemStatus before builtin128"
    );
    assert_ne!(get(&m, PARAMS) & 0x200, 0);
    finish(&mut m, &mut b, id);
    assert_eq!(get(&m, OUT + 4), 0, "real WaitEventFlag result");
    // Public SystemStatus ID and the private Vblank wait event are independent.
    Bus::write32(&mut m, 0x1f801070, !1).unwrap();
    assert_ne!(
        b.kernel().event_status(event_id).unwrap().current & 0x200,
        0
    );
}

#[test]
fn two_children_preserve_a_running_threads_branch_load_pipeline_and_complete_register_context() {
    let (mut m, mut b) = setup();
    put(
        &mut m,
        EARLY,
        &[
            mfc0(8, 13),
            0,
            imm(0x2b, 0, 8, LOG as u16),
            mfc0(8, 14),
            0,
            imm(0x2b, 0, 8, (LOG + 4) as u16),
            imm(9, 0, 8, 0x33),
            8 << 21 | 0x11,
            8 << 21 | 0x13,
            imm(9, 0, 28, 0x44),
            0x03e00008,
            imm(9, 0, 2, 1),
        ],
    );
    put(
        &mut m,
        LATE,
        &[
            mfc0(8, 12),
            0,
            imm(0x2b, 0, 8, (LOG + 8) as u16),
            imm(0x2b, 0, 28, (LOG + 12) as u16),
            0x03e00008,
            imm(9, 0, 2, 1),
        ],
    );
    put(&mut m, PARAMS, &[0x1234abcd]);
    let mut code = vec![mov(16, 31)];
    code.extend(register(&b, 0, 16, EARLY as u16, 0));
    code.extend(register(&b, 0, 200, LATE as u16, 0));
    code.extend([
        jal(native(&b, *b"intrman\0", 9)),
        0,
        imm(9, 0, 8, 0x1111),
        8 << 21 | 0x11,
        imm(9, 0, 8, 0x2222),
        8 << 21 | 0x13,
        imm(9, 0, 2, 0x77),
    ]);
    let branch = MAIN + code.len() as u32 * 4;
    code.extend([
        imm(4, 0, 0, 2),
        imm(0x23, 0, 2, PARAMS as u16),
        imm(0x2b, 0, 0, OUT as u16),
        imm(0x2b, 0, 2, (OUT + 4) as u16),
        imm(0x2b, 0, 2, (OUT + 8) as u16),
        8 << 11 | 0x10,
        9 << 11 | 0x12,
        imm(0x2b, 0, 8, (OUT + 12) as u16),
        imm(0x2b, 0, 9, (OUT + 16) as u16),
        imm(0x2b, 0, 28, (OUT + 20) as u16),
        mfc0(8, 12),
        0,
        imm(0x2b, 0, 8, (OUT + 24) as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = start(&mut m, &mut b, &code);
    for step in 0..300 {
        let s = b.step(&mut m).unwrap();
        if s.instruction.is_some_and(|i| i.pc == branch) {
            break;
        }
        assert!(step < 299, "branch not reached");
    }
    edge(&mut m, &mut b, true);
    assert_ne!(
        get(&m, LOG) & 0x80000000,
        0,
        "actual IRQ entered in the branch delay slot"
    );
    assert_eq!(get(&m, LOG + 4), branch);
    assert_eq!(get(&m, LOG + 8) & 1, 0);
    assert_eq!(
        get(&m, LOG + 12),
        GP,
        "later child receives its registered GP"
    );
    finish(&mut m, &mut b, id);
    assert_eq!(
        get(&m, OUT),
        SENTINEL,
        "taken branch still skips the fallthrough store"
    );
    assert_eq!(
        get(&m, OUT + 4),
        0x77,
        "load in preserved delay slot still has one load delay"
    );
    assert_eq!(get(&m, OUT + 8), 0x1234abcd);
    assert_eq!(
        (get(&m, OUT + 12), get(&m, OUT + 16), get(&m, OUT + 20)),
        (0x1111, 0x2222, GP)
    );
    assert_eq!(
        get(&m, OUT + 24) & 1,
        1,
        "one actual exception push/pop restores IE"
    );
}
