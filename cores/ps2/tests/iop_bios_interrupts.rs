use ps2::{
    Memory,
    iop::{Bus, Exception},
    iop_bios::{Bios, INTERRUPT_RETURN, INTERRUPT_STACK, ModuleState, NativeCall, Step},
    iop_heap::SharedSysmem,
    iop_kernel::{self as k, ThreadConfig, ThreadId, ThreadState},
};

const MAIN: u32 = 0x1000;
const HANDLER: u32 = 0x2000;
const OUT: u32 = 0x5000;
const LOG: u32 = 0x5400;
const PARAMS: u32 = 0x5800;
const GP: u32 = 0x8877_6655;
const IRQ: u32 = 4;
const SENTINEL: u32 = 0xfeed_cafe;
const JR_RA: u32 = 0x03e0_0008;
fn imm(op: u32, rs: u32, rt: u32, value: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(value)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(pc: u32) -> u32 {
    0x0c00_0000 | pc >> 2
}
fn mfc0(rt: u32, rd: u32) -> u32 {
    0x4000_0000 | rt << 16 | rd << 11
}
fn put(m: &mut Memory, a: u32, words: &[u32]) {
    for (i, w) in words.iter().copied().enumerate() {
        m.write_u32(0x1c00_0000 | (a + i as u32 * 4), w).unwrap();
    }
}
fn get(m: &Memory, a: u32) -> u32 {
    m.read_u32(0x1c00_0000 | a).unwrap()
}
fn setup() -> (Memory, Bios) {
    let mut m = Memory::new();
    let b = Bios::new(&mut m, SharedSysmem::default()).unwrap();
    put(&mut m, OUT, &[SENTINEL; 64]);
    put(&mut m, LOG, &[SENTINEL; 64]);
    (m, b)
}
fn native(b: &Bios, l: [u8; 8], o: u16) -> u32 {
    b.native_target(l, o).unwrap()
}
fn create(b: &mut Bios, m: &mut Memory, words: &[u32]) -> ThreadId {
    put(m, MAIN, words);
    let id = b
        .create_thread(
            m,
            ThreadConfig {
                entry: MAIN,
                gp: GP,
                stack_base: 0,
                stack_size: 1024,
                priority: 32,
                attr: k::TH_C,
                option: 0,
            },
        )
        .unwrap();
    b.start_thread(id, 0).unwrap();
    id
}
fn prologue(b: &Bios, arg: u32) -> Vec<u32> {
    vec![
        mov(16, 31),
        imm(9, 0, 4, IRQ as u16),
        imm(9, 0, 5, 1),
        imm(9, 0, 6, HANDLER as u16),
        imm(9, 0, 7, arg as u16),
        jal(native(b, *b"intrman\0", 4)),
        0,
        jal(native(b, *b"intrman\0", 6)),
        0,
        jal(native(b, *b"intrman\0", 9)),
        0,
    ]
}
fn until_pc(b: &mut Bios, m: &mut Memory, pc: u32) -> Vec<Step> {
    let mut v = Vec::new();
    for _ in 0..300 {
        let s = b.step(m).unwrap();
        let hit = s.instruction.is_some_and(|i| i.pc == pc);
        v.push(s);
        if hit {
            return v;
        }
    }
    panic!("did not retire PC {pc:08x}")
}
fn until_call(b: &mut Bios, m: &mut Memory, l: [u8; 8], o: u16) {
    for _ in 0..300 {
        if b.step(m).unwrap().native_call
            == Some(NativeCall {
                library: l,
                ordinal: o,
            })
        {
            return;
        }
    }
    panic!("call not reached {l:?}:{o}")
}
fn raise(m: &mut Memory) {
    m.iop_hardware.interrupt_status |= 1 << IRQ;
}
fn callback(b: &mut Bios, m: &mut Memory) -> Vec<Step> {
    let mut v = vec![b.step(m).unwrap()];
    assert_eq!(v[0].interrupt, Some(IRQ));
    assert_eq!(
        v[0].instruction.unwrap().exception,
        Some(Exception::Interrupt)
    );
    for _ in 0..500 {
        if !b.in_interrupt() {
            return v;
        }
        v.push(b.step(m).unwrap());
    }
    panic!("callback did not return")
}
fn finish(b: &mut Bios, m: &mut Memory, id: ThreadId) {
    for _ in 0..300 {
        if b.kernel().thread_status(id).is_err() {
            return;
        }
        b.step(m).unwrap();
    }
    panic!("thread did not exit")
}

#[test]
fn actual_exception_callback_and_rfe_preserve_registers_hilo_stack_and_pending_load() {
    let (mut m, mut b) = setup();
    put(
        &mut m,
        HANDLER,
        &[
            imm(0x2b, 4, 4, 0),
            imm(0x2b, 4, 28, 4),
            imm(0x2b, 4, 29, 8),
            mfc0(8, 12),
            0,
            imm(0x2b, 4, 8, 12),
            mfc0(8, 14),
            0,
            imm(0x2b, 4, 8, 16),
            0x0000_0011,
            0x0000_0013,
            imm(9, 0, 8, 0xdead),
            imm(9, 0, 28, 0xbeef),
            imm(9, 0, 2, 1),
            JR_RA,
            0,
        ],
    );
    put(&mut m, PARAMS, &[0x1234_5678]);
    let mut code = prologue(&b, LOG);
    code.extend([
        imm(9, 0, 8, 0x1234),
        imm(9, 0, 9, 0x5678),
        8 << 21 | 0x11,
        9 << 21 | 0x13,
    ]);
    let load_pc = MAIN + code.len() as u32 * 4;
    code.extend([
        imm(0x23, 0, 10, PARAMS as u16),
        imm(0x2b, 0, 10, OUT as u16),
        imm(0x2b, 0, 8, (OUT + 4) as u16),
        imm(0x2b, 0, 9, (OUT + 8) as u16),
        imm(0x2b, 0, 28, (OUT + 12) as u16),
        imm(0x2b, 0, 29, (OUT + 16) as u16),
        11 << 11 | 0x10,
        imm(0x2b, 0, 11, (OUT + 20) as u16),
        12 << 11 | 0x12,
        imm(0x2b, 0, 12, (OUT + 24) as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    let stack = b.kernel().thread_status(id).unwrap().config;
    until_pc(&mut b, &mut m, load_pc);
    raise(&mut m);
    let trace = callback(&mut b, &mut m);
    assert!(
        trace
            .iter()
            .any(|s| s.instruction.is_some_and(|i| i.pc == HANDLER))
    );
    let epilogue = trace.last().unwrap();
    assert!(epilogue.interrupt_return);
    assert_eq!(epilogue.instruction.unwrap().pc, INTERRUPT_RETURN + 4);
    assert_eq!(epilogue.instruction.unwrap().instruction, Some(0x4200_0010));
    assert_eq!(get(&m, LOG), LOG);
    assert_eq!(get(&m, LOG + 4), GP);
    assert!(INTERRUPT_STACK.contains(&get(&m, LOG + 8)));
    assert_eq!(get(&m, LOG + 12) & 0x3f, 4); // Real exception entry: IEc0,IEp1.
    assert_eq!(get(&m, LOG + 16), load_pc + 4);
    let first = b.step(&mut m).unwrap();
    assert_eq!(first.instruction.unwrap().pc, load_pc + 4);
    assert_eq!(get(&m, OUT), 0x1234_5678);
    finish(&mut b, &mut m, id);
    assert_eq!(
        [get(&m, OUT + 4), get(&m, OUT + 8), get(&m, OUT + 12)],
        [0x1234, 0x5678, GP]
    );
    assert_eq!(
        get(&m, OUT + 16),
        stack.stack_base + stack.stack_size - 0x20
    );
    assert_eq!([get(&m, OUT + 20), get(&m, OUT + 24)], [0x1234, 0x5678]);
}

#[test]
fn interrupt_between_taken_branch_and_slot_preserves_bd_epc_and_target_pipeline() {
    let (mut m, mut b) = setup();
    put(
        &mut m,
        HANDLER,
        &[
            mfc0(8, 14),
            0,
            imm(0x2b, 0, 8, LOG as u16),
            mfc0(8, 13),
            0,
            imm(0x2b, 0, 8, (LOG + 4) as u16),
            imm(9, 0, 2, 1),
            JR_RA,
            0,
        ],
    );
    let mut code = prologue(&b, 0);
    let branch = MAIN + code.len() as u32 * 4;
    code.extend([
        imm(4, 0, 0, 2),
        imm(9, 0, 8, 0x1234),
        imm(9, 0, 8, 0x7777),
        imm(0x2b, 0, 8, OUT as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    until_pc(&mut b, &mut m, branch);
    raise(&mut m);
    let irq = callback(&mut b, &mut m);
    assert_eq!(irq[0].instruction.unwrap().pc, branch + 4);
    assert_eq!(get(&m, LOG), branch);
    assert_eq!(get(&m, LOG + 4) & 0xc000_007c, 0xc000_0000);
    assert_eq!(b.step(&mut m).unwrap().instruction.unwrap().pc, branch + 4);
    assert_eq!(b.step(&mut m).unwrap().instruction.unwrap().pc, branch + 12);
    assert_eq!(get(&m, OUT), 0x1234);
    finish(&mut b, &mut m, id);
}

#[test]
fn zero_handler_result_masks_source_only_after_real_return_and_new_edges_do_not_reenter() {
    let (mut m, mut b) = setup();
    put(&mut m, HANDLER, &[imm(9, 0, 2, 0), 0, 0, JR_RA, 0]);
    let mut code = prologue(&b, 0);
    let marker = MAIN + code.len() as u32 * 4;
    code.extend([
        0,
        imm(9, 0, 8, 1),
        imm(0x2b, 0, 8, OUT as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    until_pc(&mut b, &mut m, marker);
    raise(&mut m);
    let enter = b.step(&mut m).unwrap();
    assert_eq!(
        enter.instruction.unwrap().exception,
        Some(Exception::Interrupt)
    );
    assert_eq!(m.iop_hardware.interrupt_mask & (1 << IRQ), 0);
    raise(&mut m); // Another edge while the callback's source is masked.
    let mut returns = 0;
    for _ in 0..30 {
        if !b.in_interrupt() {
            break;
        }
        let s = b.step(&mut m).unwrap();
        assert_ne!(s.instruction.unwrap().exception, Some(Exception::Interrupt));
        returns += u32::from(s.interrupt_return);
    }
    assert_eq!(returns, 1);
    assert_eq!(m.iop_hardware.interrupt_mask & (1 << IRQ), 0);
    assert_ne!(m.iop_hardware.interrupt_status & (1 << IRQ), 0);
    finish(&mut b, &mut m, id);
    assert_eq!(get(&m, OUT), 1);
}

#[test]
fn real_irq_i_signal_sema_wakes_an_idle_blocked_thread_before_its_first_store() {
    let (mut m, mut b) = setup();
    let create_sema = native(&b, *b"thsemap\0", 4);
    let wait = native(&b, *b"thsemap\0", 8);
    let signal = native(&b, *b"thsemap\0", 7);
    put(&mut m, PARAMS, &[0, 0, 0, 1]);
    put(
        &mut m,
        HANDLER,
        &[
            mov(16, 31),
            jal(signal),
            0,
            imm(0x2b, 0, 2, LOG as u16),
            imm(9, 0, 2, 1),
            16 << 21 | 8,
            0,
        ],
    );
    let mut code = vec![
        mov(16, 31),
        imm(9, 0, 4, PARAMS as u16),
        jal(create_sema),
        0,
        mov(18, 2),
    ];
    let mut setup = prologue(&b, 0);
    setup[4] = mov(7, 18); // userdata is the real sema ID.
    code.extend_from_slice(&setup[1..]);
    code.extend([
        mov(4, 18),
        jal(wait),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    until_call(&mut b, &mut m, *b"thsemap\0", 8);
    assert!(matches!(
        b.kernel().thread_status(id).unwrap().state,
        ThreadState::Waiting(_)
    ));
    assert!(b.step(&mut m).unwrap().instruction.is_none());
    raise(&mut m);
    assert!(b.interrupt_pending(&m));
    callback(&mut b, &mut m);
    assert_eq!(get(&m, LOG), 0);
    b.step(&mut m).unwrap();
    assert_eq!(get(&m, OUT), 0);
    finish(&mut b, &mut m, id);
}

#[test]
fn real_irq_i_set_event_wakes_waiter_and_marshals_output_before_resumed_load() {
    let (mut m, mut b) = setup();
    let event_create = native(&b, *b"thevent\0", 4);
    let wait = native(&b, *b"thevent\0", 10);
    let set = native(&b, *b"thevent\0", 7);
    put(&mut m, PARAMS, &[k::EA_MULTI, 0, 0]);
    put(
        &mut m,
        HANDLER,
        &[
            mov(16, 31),
            imm(9, 0, 5, 0x81),
            jal(set),
            0,
            imm(0x23, 0, 8, PARAMS as u16),
            0,
            imm(0x2b, 0, 8, LOG as u16),
            imm(9, 0, 2, 1),
            16 << 21 | 8,
            0,
        ],
    );
    let mut code = vec![
        mov(16, 31),
        imm(9, 0, 4, PARAMS as u16),
        jal(event_create),
        0,
        mov(18, 2),
    ];
    let mut setup = prologue(&b, 0);
    setup[4] = mov(7, 18);
    code.extend_from_slice(&setup[1..]);
    code.extend([
        mov(4, 18),
        imm(9, 0, 5, 0x80),
        imm(9, 0, 6, k::WEF_CLEAR as u16),
        imm(9, 0, 7, PARAMS as u16),
        jal(wait),
        0,
        imm(0x23, 0, 8, PARAMS as u16),
        0,
        imm(0x2b, 0, 8, OUT as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    until_call(&mut b, &mut m, *b"thevent\0", 10);
    raise(&mut m);
    assert_eq!(
        b.step(&mut m).unwrap().instruction.unwrap().exception,
        Some(Exception::Interrupt)
    );
    let mut granted = false;
    for _ in 0..100 {
        if !b.in_interrupt() {
            break;
        }
        let step = b.step(&mut m).unwrap();
        if step.native_call
            == Some(NativeCall {
                library: *b"thevent\0",
                ordinal: 7,
            })
        {
            assert_eq!(get(&m, PARAMS), 0x81); // Grant commits before returning iSetEventFlag.
            granted = true;
        }
    }
    assert!(granted);
    assert_eq!(get(&m, LOG), 0x81); // The same callback sees it before waiter runs.
    let first = b.step(&mut m).unwrap();
    assert_eq!(
        first.instruction.unwrap().instruction,
        Some(imm(0x23, 0, 8, PARAMS as u16))
    );
    assert_eq!(get(&m, PARAMS), 0x81);
    finish(&mut b, &mut m, id);
    assert_eq!(get(&m, OUT), 0x81);
}

#[test]
fn already_granted_event_output_is_committed_before_a_pending_irq_observes_it() {
    let (mut m, mut b) = setup();
    let create_event = native(&b, *b"thevent\0", 4);
    let wait = native(&b, *b"thevent\0", 10);
    put(&mut m, PARAMS, &[k::EA_MULTI, 0, 0]);
    put(
        &mut m,
        HANDLER,
        &[
            imm(0x23, 0, 8, PARAMS as u16),
            0,
            imm(0x2b, 0, 8, LOG as u16),
            imm(9, 0, 2, 1),
            JR_RA,
            0,
        ],
    );
    let mut code = vec![
        mov(16, 31),
        imm(9, 0, 4, PARAMS as u16),
        jal(create_event),
        0,
        mov(18, 2),
        imm(0x2b, 0, 18, (OUT + 4) as u16),
    ];
    code.extend_from_slice(&prologue(&b, 0)[1..]);
    code.extend([
        mov(4, 18),
        imm(9, 0, 5, 0x80),
        imm(9, 0, 6, k::WEF_CLEAR as u16),
        imm(9, 0, 7, PARAMS as u16),
        jal(wait),
        0,
        imm(0x23, 0, 8, PARAMS as u16),
        0,
        imm(0x2b, 0, 8, OUT as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    until_call(&mut b, &mut m, *b"thevent\0", 10);
    b.set_event(get(&m, OUT + 4), 0x80).unwrap();
    assert_eq!(
        b.kernel().thread_status(id).unwrap().state,
        ThreadState::Ready
    );
    raise(&mut m);
    callback(&mut b, &mut m);
    assert_eq!(get(&m, LOG), 0x80);
    finish(&mut b, &mut m, id);
    assert_eq!(get(&m, OUT), 0x80);
}

#[test]
fn irq_context_rejects_normal_threadman_calls_before_bad_arguments_can_touch_memory() {
    let (mut m, mut b) = setup();
    let mut handler = vec![
        mov(16, 31),
        imm(15, 0, 4, 0xffff),
        imm(13, 4, 4, 0xffff),
        mov(5, 4),
        mov(6, 4),
        mov(7, 4),
    ];
    let calls: [([u8; 8], &[u16]); 4] = [
        (
            *b"thbase\0\0",
            &[
                4, 5, 6, 8, 9, 10, 14, 16, 18, 20, 22, 24, 25, 27, 29, 31, 33, 42,
            ],
        ),
        (*b"thsemap\0", &[4, 5, 6, 8, 9, 11]),
        (*b"thevent\0", &[4, 5, 6, 8, 10, 11, 13]),
        (*b"intrman\0", &[4, 5]),
    ];
    let mut count = 0;
    for (l, ordinals) in calls {
        for &o in ordinals {
            handler.extend([
                jal(native(&b, l, o)),
                0,
                imm(0x2b, 0, 2, (LOG + count * 4) as u16),
            ]);
            count += 1;
        }
    }
    handler.extend([imm(9, 0, 2, 1), 16 << 21 | 8, 0]);
    put(&mut m, HANDLER, &handler);
    let mut code = prologue(&b, 0);
    let marker = MAIN + code.len() as u32 * 4;
    code.extend([0, 16 << 21 | 8, 0]);
    let id = create(&mut b, &mut m, &code);
    until_pc(&mut b, &mut m, marker);
    raise(&mut m);
    callback(&mut b, &mut m);
    for i in 0..count {
        assert_eq!(
            get(&m, LOG + i * 4),
            k::KE_ILLEGAL_CONTEXT as u32,
            "call{i}"
        );
    }
    finish(&mut b, &mut m, id);
}

#[test]
fn thread_context_rejects_irq_only_imports_but_i_refer_thread_status_is_shared_abi() {
    let (mut m, mut b) = setup();
    let mut code = vec![
        mov(16, 31),
        imm(15, 0, 4, 0xffff),
        imm(13, 4, 4, 0xffff),
        mov(5, 4),
    ];
    let mut n = 0;
    for (l, ordinals) in [
        (*b"thbase\0\0", &[11, 15, 17, 19, 26, 28, 30, 32][..]),
        (*b"thsemap\0", &[7, 12][..]),
        (*b"thevent\0", &[7, 9, 14][..]),
    ] {
        for &o in ordinals {
            code.extend([
                jal(native(&b, l, o)),
                0,
                imm(0x2b, 0, 2, (OUT + n * 4) as u16),
            ]);
            n += 1;
        }
    }
    let refer_arg = code.len();
    code.extend([
        imm(9, 0, 4, 0), // Patched with the actual created thread below.
        imm(9, 0, 5, PARAMS as u16),
        jal(native(&b, *b"thbase\0\0", 23)),
        0,
        imm(0x2b, 0, 2, (OUT + n * 4) as u16),
        16 << 21 | 8,
        0,
    ]);
    let id = create(&mut b, &mut m, &code);
    put(&mut m,MAIN+refer_arg as u32*4,&[imm(9,0,4,id as u16)]);
    finish(&mut b, &mut m, id);
    for i in 0..n {
        assert_eq!(get(&m, OUT + i * 4), k::KE_ILLEGAL_CONTEXT as u32);
    }
    assert_eq!(get(&m, OUT + n * 4), 0);
    assert_eq!(get(&m, PARAMS + 8), k::THS_RUN);
}

#[test]
fn interrupt_between_native_jr_and_nop_keeps_the_original_import_continuation() {
    let (mut m, mut b) = setup();
    let get_id = native(&b, *b"thbase\0\0", 20);
    put(&mut m, HANDLER, &[imm(9, 0, 2, 1), JR_RA, 0]);
    let mut code = prologue(&b, 0);
    code.extend([jal(get_id), 0, imm(0x2b, 0, 2, OUT as u16), 16 << 21 | 8, 0]);
    let id = create(&mut b, &mut m, &code);
    until_pc(&mut b, &mut m, get_id);
    raise(&mut m);
    callback(&mut b, &mut m);
    let nop = b.step(&mut m).unwrap();
    assert_eq!(nop.instruction.unwrap().pc, get_id + 4);
    assert_eq!(
        nop.native_call,
        Some(NativeCall {
            library: *b"thbase\0\0",
            ordinal: 20
        })
    );
    finish(&mut b, &mut m, id);
    assert_eq!(get(&m, OUT), id);
}

#[test]
fn irq_i_terminate_can_stop_the_interrupted_thread_by_explicit_id_without_resuming_it() {
    let (mut m, mut b) = setup();
    let terminate = native(&b, *b"thbase\0\0", 11);
    put(
        &mut m,
        HANDLER,
        &[
            mov(16, 31),
            jal(terminate),
            0,
            imm(0x2b, 0, 2, LOG as u16),
            imm(9, 0, 2, 1),
            16 << 21 | 8,
            0,
        ],
    );
    let mut code = prologue(&b, 0);
    let marker = MAIN + code.len() as u32 * 4;
    code.extend([0, imm(0x2b, 0, 2, OUT as u16), 16 << 21 | 8, 0]);
    let id = create(&mut b, &mut m, &code);
    // Firmware-private events share the kernel ID space. Pass the actual
    // created thread to the interrupt callback instead of assuming ID 1.
    put(&mut m, MAIN + 4 * 4, &[imm(9, 0, 7, id as u16)]);
    until_pc(&mut b, &mut m, marker);
    raise(&mut m);
    callback(&mut b, &mut m);
    assert_eq!(get(&m, LOG), 0);
    assert_eq!(
        b.kernel().thread_status(id).unwrap().state,
        ThreadState::Dormant
    );
    assert_eq!(get(&m, OUT), SENTINEL);
    assert!(b.step(&mut m).unwrap().instruction.is_none());
}

#[test]
fn native_intrman_control_imports_apply_real_read_disable_and_restore_masks() {
    let (mut m, mut b) = setup();
    let mut code = vec![
        mov(16, 31),
        jal(native(&b, *b"intrman\0", 9)),
        0,
        imm(9, 0, 4, PARAMS as u16),
        jal(native(&b, *b"intrman\0", 17)),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        jal(native(&b, *b"intrman\0", 17)),
        0,
        imm(0x2b, 0, 2, (OUT + 4) as u16),
        imm(9, 0, 4, 1),
        jal(native(&b, *b"intrman\0", 18)),
        0,
        imm(9, 0, 4, IRQ as u16),
        jal(native(&b, *b"intrman\0", 6)),
        0,
        imm(9, 0, 5, (PARAMS + 4) as u16),
        jal(native(&b, *b"intrman\0", 7)),
        0,
        imm(0x2b, 0, 2, (OUT + 8) as u16),
    ];
    code.extend([16 << 21 | 8, 0]);
    let id = create(&mut b, &mut m, &code);
    finish(&mut b, &mut m, id);
    assert_eq!(get(&m, OUT), 0);
    assert_eq!(get(&m, OUT + 4), (-102i32) as u32);
    assert_eq!(get(&m, PARAMS), 0); // Second CpuSuspendIntr reports already disabled.
    assert_eq!(get(&m, PARAMS + 4), IRQ);
    assert_eq!(get(&m, OUT + 8), 0);
    assert_eq!(m.iop_hardware.interrupt_control, 1);
    assert_eq!(m.iop_hardware.interrupt_mask & (1 << IRQ), 0);
}

fn simple_irx(words: &[u32]) -> Vec<u8> {
    fn word(b: &mut [u8], a: usize, v: u32) {
        b[a..a + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn half(b: &mut [u8], a: usize, v: u16) {
        b[a..a + 2].copy_from_slice(&v.to_le_bytes());
    }
    let mut b = vec![0; 0x198];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut b, 16, 0xff80);
    half(&mut b, 18, 8);
    word(&mut b, 20, 1);
    word(&mut b, 28, 52);
    half(&mut b, 40, 52);
    half(&mut b, 42, 32);
    half(&mut b, 44, 2);
    word(&mut b, 52, 0x7000_0080);
    word(&mut b, 56, 0x180);
    word(&mut b, 68, 24);
    word(&mut b, 84, 1);
    word(&mut b, 88, 0x80);
    word(&mut b, 100, 0x100);
    word(&mut b, 104, 0x100);
    word(&mut b, 108, 7);
    word(&mut b, 112, 16);
    for (i, v) in [u32::MAX, 0, 0x80, 0x100, 0, 0].into_iter().enumerate() {
        word(&mut b, 0x180 + i * 4, v);
    }
    for (i, v) in words.iter().copied().enumerate() {
        word(&mut b, 0x80 + i * 4, v);
    }
    b
}

#[test]
fn pending_transport_dma9_and10_flags_are_not_stolen_and_do_not_starve_module_code() {
    let (mut m, mut b) = setup();
    // Real SIF0 source and SIF1 destination transfers. The transport owner has
    // not acknowledged either completion; both therefore assert shared IRQ3.
    put(
        &mut m,
        0x6000,
        &[0x7000 | (1 << 31), 4, 0x7000_0001, 0x100000, 0, 0],
    );
    put(&mut m, 0x7000, &[1, 2, 3, 4]);
    for (a, v) in [
        (0x1f80_1570, 0x8800),
        (0x1f80_1578, 1),
        (0x1f80_157c, 1),
        (0x1f80_10f4, 1 << 23),
        (0x1f80_1574, (1 << 18) | (1 << 19)),
        (0x1f80_1074, 8),
        (0x1f80_1078, 1),
        (0x1f80_152c, 0x6000),
        (0x1f80_1528, 0x0100_0701),
    ] {
        Bus::write32(&mut m, a, v).unwrap();
    }
    let tag = u128::from(0x7200u32 | (1 << 31)) | (4u128 << 32);
    m.sif.fifo[1].push_quad(tag).unwrap();
    m.sif.fifo[1].push_quad(0x1234).unwrap();
    Bus::write32(&mut m, 0x1f80_1538, 0x4100_0300).unwrap();
    m.advance(1);
    assert_eq!(m.device_error, None);
    let flags = Bus::read32(&mut m, 0x1f80_1574).unwrap();
    assert_eq!(flags & 0x0c00_0000, 0x0c00_0000);
    assert!(Bus::irq_pending(&m));
    assert!(!b.interrupt_pending(&m)); // Those pending sources belong to SIF.
    let image = simple_irx(&[
        mfc0(8, 13),
        0,
        imm(0x2b, 0, 8, OUT as u16),
        imm(9, 0, 2, 0),
        JR_RA,
        0,
    ]);
    let id = b.load_module(&mut m, &image).unwrap();
    let thread = b.start_module(&mut m, id, &[]).unwrap();
    finish(&mut b, &mut m, thread);
    assert_eq!(b.module_status(id).unwrap().state, ModuleState::Returned(0));
    assert_eq!(get(&m, OUT) & 0x400, 0x400); // Cause still samples the physical line.
    assert_eq!(Bus::read32(&mut m, 0x1f80_1574).unwrap(), flags);
    assert_eq!(m.sif.fifo[0].len(), 8); // No fake receive or transmission.
    assert!(Bus::irq_pending(&m));
}

#[test]
fn query_context_stack_and_i_refer_thread_are_real_inside_the_guest_callback() {
    let (mut m, mut b) = setup();
    let query = native(&b, *b"intrman\0", 23);
    let stack = native(&b, *b"intrman\0", 24);
    let refer = native(&b, *b"thbase\0\0", 23);
    put(
        &mut m,
        HANDLER,
        &[
            mov(16, 31),
            jal(query),
            0,
            imm(0x2b, 0, 2, LOG as u16),
            mov(4, 29),
            jal(stack),
            0,
            imm(0x2b, 0, 2, (LOG + 4) as u16),
            imm(9, 0, 4, 1),
            imm(9, 0, 5, PARAMS as u16),
            jal(refer),
            0,
            imm(0x2b, 0, 2, (LOG + 8) as u16),
            imm(9, 0, 2, 1),
            16 << 21 | 8,
            0,
        ],
    );
    let mut code = prologue(&b, 0);
    code.extend([
        jal(query),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        0,
        16 << 21 | 8,
        0,
    ]);
    let marker = MAIN + (code.len() as u32 - 3) * 4;
    let id = create(&mut b, &mut m, &code);
    put(&mut m, HANDLER + 8 * 4, &[imm(9, 0, 4, id as u16)]);
    until_pc(&mut b, &mut m, marker);
    raise(&mut m);
    callback(&mut b, &mut m);
    assert_eq!(get(&m, OUT), 0);
    assert_eq!(
        [get(&m, LOG), get(&m, LOG + 4), get(&m, LOG + 8)],
        [1, 1, 0]
    );
    assert_eq!(get(&m, PARAMS + 8), k::THS_RUN);
    finish(&mut b, &mut m, id);
}
