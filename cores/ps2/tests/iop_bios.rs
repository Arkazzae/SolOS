use ps2::{
    Memory,
    iop_bios::{Bios, Error, ModuleState, NativeCall, Step},
    iop_heap::{AllocationMode, Block, SharedSysmem},
    iop_kernel::{self as k, ThreadConfig, ThreadId, ThreadState, WaitReason},
    iop_linker::LinkError,
};

const CODE: u32 = 0x1000;
const OUT: u32 = 0x5000;
const PARAMS: u32 = 0x5100;
const EVENT_OUT: u32 = 0x5200;
const SENTINEL: u32 = 0xfeed_cafe;
const JR_RA: u32 = 0x03e0_0008;

fn imm(op: u32, rs: u32, rt: u32, value: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(value)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(address: u32) -> u32 {
    0x0c00_0000 | (address >> 2 & 0x03ff_ffff)
}
fn ret() -> [u32; 2] {
    [16 << 21 | 8, 0] // JR s0 / NOP; s0 owns the initial BIOS return address.
}
fn write(memory: &mut Memory, address: u32, words: &[u32]) {
    for (i, word) in words.iter().copied().enumerate() {
        memory
            .write_u32(0x1c00_0000 | (address + i as u32 * 4), word)
            .unwrap();
    }
}
fn read(memory: &Memory, address: u32) -> u32 {
    memory.read_u32(0x1c00_0000 | address).unwrap()
}
fn setup() -> (Memory, Bios, SharedSysmem) {
    let mut memory = Memory::new();
    let sysmem = SharedSysmem::default();
    let bios = Bios::new(&mut memory, sysmem.clone()).unwrap();
    write(&mut memory, OUT, &[SENTINEL; 16]);
    (memory, bios, sysmem)
}
fn target(bios: &Bios, library: [u8; 8], ordinal: u16) -> u32 {
    bios.native_target(library, ordinal).unwrap()
}
fn create(bios: &mut Bios, memory: &mut Memory, entry: u32, attr: u32) -> ThreadId {
    bios.create_thread(
        memory,
        ThreadConfig {
            entry,
            gp: 0x1234_5678,
            stack_base: 0,
            stack_size: 0x381,
            priority: 32,
            attr,
            option: 0,
        },
    )
    .unwrap()
}
fn start(bios: &mut Bios, memory: &mut Memory, words: &[u32]) -> ThreadId {
    write(memory, CODE, words);
    let id = create(bios, memory, CODE, k::TH_C);
    bios.start_thread(id, 0).unwrap();
    id
}
fn until_call(bios: &mut Bios, memory: &mut Memory, library: [u8; 8], ordinal: u16) -> Vec<Step> {
    let mut trace = Vec::new();
    for _ in 0..100 {
        let step = bios.step(memory).unwrap();
        let found = step.native_call == Some(NativeCall { library, ordinal });
        trace.push(step);
        if found {
            return trace;
        }
    }
    panic!("native call {library:?}:{ordinal} did not execute");
}
fn finish(bios: &mut Bios, memory: &mut Memory, id: ThreadId) -> Vec<Step> {
    let mut trace = Vec::new();
    for _ in 0..200 {
        if bios.kernel().thread_status(id).is_err() {
            return trace;
        }
        trace.push(bios.step(memory).unwrap());
    }
    panic!("thread {id} did not return");
}

#[test]
fn ordinary_instructions_keep_fifo_position_dispatch_count_and_load_delay() {
    let (mut memory, mut bios, _) = setup();
    write(&mut memory, PARAMS, &[12345]);
    let id = start(
        &mut bios,
        &mut memory,
        &[
            imm(9, 0, 8, 77),
            imm(0x23, 0, 8, PARAMS as u16),
            imm(0x2b, 0, 8, OUT as u16), // delay: still 77
            imm(4, 0, 0, 2),
            imm(0x2b, 0, 8, OUT as u16 + 4),
            imm(0x2b, 0, 0, OUT as u16 + 4), // skipped
            JR_RA,
            0,
        ],
    );
    let peer = create(&mut bios, &mut memory, CODE, k::TH_C);
    bios.start_thread(peer, 0).unwrap();
    for (i, offset) in [0, 4, 8, 12, 16, 24, 28].into_iter().enumerate() {
        let step = bios.step(&mut memory).unwrap();
        assert_eq!(step.thread_id, Some(id));
        assert_eq!(step.instruction.unwrap().pc, CODE + offset);
        assert_eq!(bios.kernel().switch_count(), i as u32 + 1);
        assert_eq!(bios.kernel().current_thread(), None);
        assert_eq!(bios.kernel().thread_state(id), Some(ThreadState::Ready));
    }
    assert_eq!(read(&memory, OUT), 77);
    assert_eq!(read(&memory, OUT + 4), 12345);
    finish(&mut bios, &mut memory, id);
    assert_eq!(bios.step(&mut memory).unwrap().thread_id, Some(peer));
}

#[test]
fn actual_jal_jr_and_nop_retire_before_native_result_reaches_the_caller() {
    let (mut memory, mut bios, sysmem) = setup();
    let get_id = target(&bios, *b"thbase\0\0", 20);
    assert_eq!(read(&memory, get_id), JR_RA);
    assert_eq!(read(&memory, get_id + 4), 0);
    let id = start(
        &mut bios,
        &mut memory,
        &[
            mov(16, 31),
            jal(get_id),
            imm(9, 0, 2, 0x55),
            imm(0x2b, 0, 2, OUT as u16),
            ret()[0],
            ret()[1],
        ],
    );
    let trace = until_call(&mut bios, &mut memory, *b"thbase\0\0", 20);
    let retired: Vec<_> = trace
        .iter()
        .map(|s| {
            let i = s.instruction.unwrap();
            (i.pc, i.instruction.unwrap())
        })
        .collect();
    assert_eq!(
        retired,
        vec![
            (CODE, mov(16, 31)),
            (CODE + 4, jal(get_id)),
            (CODE + 8, imm(9, 0, 2, 0x55)),
            (get_id, JR_RA),
            (get_id + 4, 0),
        ]
    );
    assert!(trace[..4].iter().all(|s| s.native_call.is_none()));
    assert_eq!(read(&memory, OUT), SENTINEL);
    assert_eq!(
        bios.step(&mut memory).unwrap().instruction.unwrap().pc,
        CODE + 12
    );
    assert_eq!(read(&memory, OUT), id);
    finish(&mut bios, &mut memory, id);
    assert!(sysmem.snapshot().allocations.is_empty());
}

#[test]
fn native_thunk_and_program_lookup_accept_physical_kseg_and_ram_mirror_entries() {
    for alias in [
        0,
        0x8000_0000,
        0xa000_0000,
        0x0020_0000,
        0x8020_0000,
        0xa020_0000,
    ] {
        let (mut memory, mut bios, _) = setup();
        let native = target(&bios, *b"sysmem\0\0", 6);
        let entry = CODE | alias;
        let aliased_target = native | alias;
        write(
            &mut memory,
            CODE,
            &[
                mov(16, 31),
                jal(aliased_target),
                0,
                imm(0x2b, 0, 2, OUT as u16),
                ret()[0],
                ret()[1],
            ],
        );
        let id = create(&mut bios, &mut memory, entry, k::TH_C);
        bios.start_thread(id, 0).unwrap();
        let trace = until_call(&mut bios, &mut memory, *b"sysmem\0\0", 6);
        let last = trace.last().unwrap().instruction.unwrap();
        assert_eq!(last.pc, aliased_target + 4, "alias {alias:08x}");
        assert_eq!(last.instruction, Some(0));
        finish(&mut bios, &mut memory, id);
        assert_eq!(read(&memory, OUT), 0x20_0000, "alias {alias:08x}");
    }
}

#[test]
fn pending_v0_load_in_jal_delay_retires_before_the_native_function_result() {
    let (mut memory, mut bios, _) = setup();
    let get_id = target(&bios, *b"thbase\0\0", 20);
    write(&mut memory, PARAMS, &[0xdead_beef]);
    let id = start(
        &mut bios,
        &mut memory,
        &[
            mov(16, 31),
            jal(get_id),
            imm(0x23, 0, 2, PARAMS as u16),
            imm(0x2b, 0, 2, OUT as u16),
            0,
            ret()[0],
            ret()[1],
        ],
    );
    let trace = finish(&mut bios, &mut memory, id);
    assert!(trace.iter().any(|s| s.native_call
        == Some(NativeCall {
            library: *b"thbase\0\0",
            ordinal: 20
        })));
    assert_eq!(read(&memory, OUT), id);
    assert_ne!(read(&memory, OUT), 0xdead_beef);
}

#[test]
fn actual_wait_sema_blocks_and_resumes_at_the_first_caller_instruction_with_v0() {
    let (mut memory, mut bios, _) = setup();
    let create_sema = target(&bios, *b"thsemap\0", 4);
    let wait = target(&bios, *b"thsemap\0", 8);
    write(&mut memory, PARAMS, &[0, 0, 0, 1]);
    let words = [
        mov(16, 31),
        imm(9, 0, 4, PARAMS as u16),
        jal(create_sema),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        mov(4, 2),
        jal(wait),
        0,
        imm(0x2b, 0, 2, (OUT + 4) as u16),
        ret()[0],
        ret()[1],
    ];
    let id = start(&mut bios, &mut memory, &words);
    until_call(&mut bios, &mut memory, *b"thsemap\0", 8);
    let sema = read(&memory, OUT);
    assert_eq!(
        bios.kernel().thread_status(id).unwrap().state,
        ThreadState::Waiting(WaitReason::Semaphore(sema))
    );
    for _ in 0..3 {
        assert!(bios.step(&mut memory).unwrap().instruction.is_none());
    }
    assert_eq!(read(&memory, OUT + 4), SENTINEL);
    bios.signal_semaphore(sema).unwrap();
    let resumed = bios.step(&mut memory).unwrap();
    assert_eq!(resumed.instruction.unwrap().pc, CODE + 8 * 4);
    assert_eq!(read(&memory, OUT + 4), 0);
    finish(&mut bios, &mut memory, id);
}

#[test]
fn wait_event_marshals_full_preclear_output_before_the_first_resumed_load() {
    let (mut memory, mut bios, _) = setup();
    let create_event = target(&bios, *b"thevent\0", 4);
    let wait = target(&bios, *b"thevent\0", 10);
    let poll = target(&bios, *b"thevent\0", 11);
    write(&mut memory, PARAMS, &[k::EA_MULTI, 0, 0]);
    write(&mut memory, EVENT_OUT, &[SENTINEL]);
    let words = [
        mov(16, 31),
        imm(9, 0, 4, PARAMS as u16),
        jal(create_event),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        mov(4, 2),
        imm(9, 0, 5, 0x80),
        imm(9, 0, 6, k::WEF_CLEAR as u16),
        imm(9, 0, 7, EVENT_OUT as u16),
        jal(wait),
        0,
        imm(0x23, 0, 8, EVENT_OUT as u16),
        0,
        imm(0x2b, 0, 8, (OUT + 4) as u16),
        imm(0x2b, 0, 2, (OUT + 8) as u16),
        jal(poll),
        0,
        imm(0x2b, 0, 2, (OUT + 12) as u16),
        ret()[0],
        ret()[1],
    ];
    let id = start(&mut bios, &mut memory, &words);
    until_call(&mut bios, &mut memory, *b"thevent\0", 10);
    assert!(matches!(
        bios.kernel().thread_status(id).unwrap().state,
        ThreadState::Waiting(WaitReason::Event { .. })
    ));
    assert_eq!(read(&memory, EVENT_OUT), SENTINEL);
    assert!(bios.step(&mut memory).unwrap().instruction.is_none());
    bios.set_event(read(&memory, OUT), 0x81).unwrap();
    let first = bios.step(&mut memory).unwrap();
    assert_eq!(first.instruction.unwrap().pc, CODE + 11 * 4);
    assert_eq!(read(&memory, EVENT_OUT), 0x81);
    finish(&mut bios, &mut memory, id);
    assert_eq!(read(&memory, OUT + 4), 0x81);
    assert_eq!(read(&memory, OUT + 8), 0);
    assert_eq!(read(&memory, OUT + 12), k::KE_EVF_COND as u32);
}

#[test]
fn delay_thread_has_real_minimum_100us_deadline_and_no_early_continuation() {
    // Numeric clock vectors at 36.864MHz, including the SDK minimum100us.
    for (usec, ticks) in [
        (0, 3686),
        (1, 3686),
        (99, 3686),
        (100, 3686),
        (101, 3723),
        (1000, 36864),
    ] {
        let (mut memory, mut bios, _) = setup();
        let delay = target(&bios, *b"thbase\0\0", 33);
        let id = start(
            &mut bios,
            &mut memory,
            &[
                mov(16, 31),
                imm(9, 0, 4, usec),
                jal(delay),
                0,
                imm(0x2b, 0, 2, OUT as u16),
                ret()[0],
                ret()[1],
            ],
        );
        until_call(&mut bios, &mut memory, *b"thbase\0\0", 33);
        assert_eq!(bios.kernel().next_deadline(), Some(ticks));
        bios.advance_ticks(ticks - 1).unwrap();
        assert!(bios.step(&mut memory).unwrap().instruction.is_none());
        assert_eq!(read(&memory, OUT), SENTINEL);
        bios.advance_ticks(1).unwrap();
        let resumed = bios.step(&mut memory).unwrap();
        assert_eq!(resumed.instruction.unwrap().pc, CODE + 16);
        assert_eq!(read(&memory, OUT), 0);
        finish(&mut bios, &mut memory, id);
    }
}

// A small original ELF32/IRX wire fixture: one executable PT_LOAD, IOPMOD,
// no module-ID pointer and no relocations. BAL can call its relative import
// stub without an address relocation; the loader must still patch that stub.
fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn irx(words: &[u32], imports: &[u16]) -> Vec<u8> {
    let mut bytes = vec![0; 0x298];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 28, 52);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 2);
    put(&mut bytes, 52, 0x7000_0080);
    put(&mut bytes, 56, 0x280);
    put(&mut bytes, 68, 24);
    put(&mut bytes, 84, 1);
    put(&mut bytes, 88, 0x80);
    put(&mut bytes, 100, 0x200);
    put(&mut bytes, 104, 0x240);
    put(&mut bytes, 108, 7);
    put(&mut bytes, 112, 16);
    for (i, value) in [u32::MAX, 0, 0x1c0, 0x180, 0x80, 0x40]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, 0x280 + i * 4, value);
    }
    for (i, word) in words.iter().copied().enumerate() {
        put(&mut bytes, 0x80 + i * 4, word);
    }
    if !imports.is_empty() {
        put(&mut bytes, 0x180, 0x41e0_0000);
        half(&mut bytes, 0x188, 0x101);
        bytes[0x18c..0x194].copy_from_slice(b"sysmem\0\0");
        for (i, ordinal) in imports.iter().copied().enumerate() {
            put(&mut bytes, 0x194 + i * 8, JR_RA);
            put(&mut bytes, 0x198 + i * 8, 0x2400_0000 | u32::from(ordinal));
        }
    }
    bytes
}

#[test]
fn irx_loading_is_dormant_then_real_start_observes_argv_gp_and_returns() {
    let (mut memory, mut bios, sysmem) = setup();
    let module_bytes = irx(
        &[
            imm(0x2b, 0, 4, OUT as u16),
            imm(0x2b, 0, 5, (OUT + 4) as u16),
            imm(0x2b, 0, 28, (OUT + 8) as u16),
            imm(0x23, 5, 8, 0),
            0,
            imm(0x24, 8, 9, 0),
            0,
            imm(0x2b, 0, 9, (OUT + 12) as u16),
            imm(0x23, 5, 8, 4),
            0,
            imm(0x24, 8, 9, 0),
            0,
            imm(0x2b, 0, 9, (OUT + 16) as u16),
            imm(0x23, 5, 8, 8),
            0,
            imm(0x2b, 0, 8, (OUT + 20) as u16),
            imm(9, 0, 2, (-8i16) as u16), // Low bits0 retain residency.
            JR_RA,
            0,
        ],
        &[],
    );
    let id = bios.load_module(&mut memory, &module_bytes).unwrap();
    let module = bios.module_status(id).unwrap();
    assert_eq!(module.state, ModuleState::Loaded);
    assert_eq!(module.size, 0x300);
    assert_eq!(read(&memory, OUT), SENTINEL);
    assert!(bios.step(&mut memory).unwrap().instruction.is_none());
    assert_eq!(sysmem.snapshot().allocations.len(), 1);
    let tid = bios
        .start_module(&mut memory, id, &[b"alpha", b"Beta"])
        .unwrap();
    assert_eq!(
        bios.module_status(id).unwrap().state,
        ModuleState::Starting(tid)
    );
    assert_eq!(sysmem.snapshot().allocations.len(), 3); // Module, argv, stack.
    let trace = finish(&mut bios, &mut memory, tid);
    assert!(trace.iter().any(|s| s.module_return == Some((id, -8))));
    assert_eq!(
        bios.module_status(id).unwrap().state,
        ModuleState::Returned(-8)
    );
    assert_eq!(read(&memory, OUT), 2);
    assert_eq!(read(&memory, OUT + 8), module.base + 0x1c0);
    assert_eq!(read(&memory, OUT + 12), u32::from(b'a'));
    assert_eq!(read(&memory, OUT + 16), u32::from(b'B'));
    assert_eq!(read(&memory, OUT + 20), 0); // argv[argc] is NULL.
    let argv = read(&memory, OUT + 4);
    let first = read(&memory, argv);
    let second = read(&memory, argv + 4);
    assert_eq!(memory.read(0x1c00_0000 | first, 6).unwrap(), b"alpha\0");
    assert_eq!(memory.read(0x1c00_0000 | second, 5).unwrap(), b"Beta\0");
    assert_eq!(
        sysmem.snapshot().allocations,
        vec![Block {
            address: module.base,
            size: module.size
        }]
    );
}

#[test]
fn linked_irx_import_executes_its_j_stub_native_jr_and_actual_return_value() {
    let (mut memory, mut bios, _) = setup();
    let get_size = target(&bios, *b"sysmem\0\0", 6);
    let bytes = irx(
        &[
            mov(16, 31),
            0x0411_0043,
            0, // BAL relative import at image+0x114.
            imm(0x2b, 0, 2, OUT as u16),
            ret()[0],
            ret()[1],
        ],
        &[6],
    );
    let id = bios.load_module(&mut memory, &bytes).unwrap();
    let base = bios.module_status(id).unwrap().base;
    assert_eq!(read(&memory, base + 0x114), 0x0800_0000 | get_size >> 2);
    assert_eq!(read(&memory, base + 0x118), 0x2400_0006);
    let tid = bios.start_module(&mut memory, id, &[]).unwrap();
    let trace = finish(&mut bios, &mut memory, tid);
    let pcs: Vec<_> = trace
        .iter()
        .filter_map(|s| s.instruction.map(|i| i.pc))
        .collect();
    assert!(pcs.windows(5).any(|p| p
        == [
            base + 0x114,
            base + 0x118,
            get_size,
            get_size + 4,
            base + 12
        ]));
    assert_eq!(read(&memory, OUT), 0x20_0000);
    assert_eq!(
        bios.module_status(id).unwrap().state,
        ModuleState::Returned(0x20_0000)
    );
}

#[test]
fn module_entry_exit_delete_is_not_a_return_and_reclaims_args_and_stack_only() {
    let (mut memory, mut bios, sysmem) = setup();
    let exit_delete = target(&bios, *b"thbase\0\0", 9);
    let bytes = irx(
        &[
            imm(0x2b, 0, 4, OUT as u16),
            imm(0x2b, 0, 5, (OUT + 4) as u16),
            jal(exit_delete),
            0,
            imm(0x2b, 0, 2, (OUT + 8) as u16), // Must never be reached.
            JR_RA,
            0,
        ],
        &[],
    );
    let module_id = bios.load_module(&mut memory, &bytes).unwrap();
    let module = bios.module_status(module_id).unwrap();
    let loaded = memory
        .read(0x1c00_0000 | module.base, module.size as usize)
        .unwrap()
        .to_vec();
    let tid = bios
        .start_module(&mut memory, module_id, &[b"one", b"two"])
        .unwrap();
    assert_eq!(sysmem.snapshot().allocations.len(), 3);
    let trace = finish(&mut bios, &mut memory, tid);
    assert!(trace.iter().any(|s| s.native_call
        == Some(NativeCall {
            library: *b"thbase\0\0",
            ordinal: 9
        })));
    assert!(trace.iter().all(|s| s.module_return.is_none()));
    assert_eq!(
        bios.module_status(module_id).unwrap().state,
        ModuleState::ExitedWithoutReturn
    );
    assert_eq!(read(&memory, OUT), 2);
    assert_ne!(read(&memory, OUT + 4), 0);
    assert_eq!(read(&memory, OUT + 8), SENTINEL);
    assert_eq!(
        sysmem.snapshot().allocations,
        vec![Block {
            address: module.base,
            size: module.size
        }]
    );
    assert_eq!(
        memory
            .read(0x1c00_0000 | module.base, module.size as usize)
            .unwrap(),
        loaded
    );
}

#[test]
fn terminate_and_restart_after_native_jr_discards_the_old_delay_continuation() {
    let (mut memory, mut bios, sysmem) = setup();
    let get_id = target(&bios, *b"thbase\0\0", 20);
    let terminate = target(&bios, *b"thbase\0\0", 10);
    let restart = target(&bios, *b"thbase\0\0", 6);
    write(
        &mut memory,
        CODE,
        &[
            mov(16, 31),
            imm(0x2b, 0, 4, (OUT + 4) as u16),
            jal(get_id),
            0,
            imm(0x2b, 0, 2, OUT as u16),
            ret()[0],
            ret()[1],
        ],
    );
    let a = bios
        .create_thread(
            &mut memory,
            ThreadConfig {
                entry: CODE,
                gp: 0,
                stack_base: 0,
                stack_size: 0x400,
                priority: 20,
                attr: k::TH_C,
                option: 0,
            },
        )
        .unwrap();
    let b_entry = CODE + 0x800;
    write(
        &mut memory,
        b_entry,
        &[
            mov(16, 31),
            imm(9, 0, 4, a as u16),
            jal(terminate),
            0,
            imm(0x2b, 0, 2, (OUT + 8) as u16),
            imm(9, 0, 4, a as u16),
            imm(9, 0, 5, 0x55),
            jal(restart),
            0,
            imm(0x2b, 0, 2, (OUT + 12) as u16),
            ret()[0],
            ret()[1],
        ],
    );
    let b = bios
        .create_thread(
            &mut memory,
            ThreadConfig {
                entry: b_entry,
                gp: 0,
                stack_base: 0,
                stack_size: 0x400,
                priority: 10,
                attr: k::TH_C,
                option: 0,
            },
        )
        .unwrap();
    bios.start_thread(a, 0x11).unwrap();
    let mut trace = Vec::new();
    for _ in 0..5 {
        trace.push(bios.step(&mut memory).unwrap());
    }
    let interrupted = trace.last().unwrap();
    assert_eq!(interrupted.instruction.unwrap().pc, get_id);
    assert_eq!(interrupted.instruction.unwrap().instruction, Some(JR_RA));
    assert_eq!(interrupted.native_call, None); // Native delay NOP has not retired.
    assert_eq!(read(&memory, OUT + 4), 0x11);
    assert_eq!(read(&memory, OUT), SENTINEL);
    bios.start_thread(b, 0).unwrap(); // Higher priority preempts A between JR/NOP.
    for _ in 0..200 {
        if bios.kernel().thread_status(a).is_err() && bios.kernel().thread_status(b).is_err() {
            break;
        }
        trace.push(bios.step(&mut memory).unwrap());
    }
    assert!(bios.kernel().thread_status(a).is_err());
    assert!(bios.kernel().thread_status(b).is_err());
    assert_eq!(
        trace
            .iter()
            .filter(|s| s.thread_id == Some(a) && s.instruction.unwrap().pc == CODE)
            .count(),
        2
    );
    assert_eq!(
        trace
            .iter()
            .filter(|s| s.native_call
                == Some(NativeCall {
                    library: *b"thbase\0\0",
                    ordinal: 20
                }))
            .count(),
        1
    );
    assert_eq!(read(&memory, OUT), a);
    assert_eq!(read(&memory, OUT + 4), 0x55);
    assert_eq!(read(&memory, OUT + 8), 0);
    assert_eq!(read(&memory, OUT + 12), 0);
    assert!(sysmem.snapshot().allocations.is_empty());
}

#[test]
fn unresolved_late_import_rolls_back_allocator_memory_module_id_and_publication() {
    let (mut memory, mut bios, sysmem) = setup();
    let before = memory.read(0x1c00_0000, 0x20_0000).unwrap().to_vec();
    let ownership = sysmem.snapshot();
    let libraries = bios.libraries().len();
    let invalid = irx(&[imm(9, 0, 2, 7), JR_RA, 0], &[6, 99]);
    assert!(matches!(
        bios.load_module(&mut memory, &invalid),
        Err(Error::Link(LinkError::MissingOrdinal { ordinal: 99, .. }))
    ));
    assert_eq!(sysmem.snapshot(), ownership);
    assert_eq!(memory.read(0x1c00_0000, 0x20_0000).unwrap(), before);
    assert!(bios.module_status(1).is_none());
    assert_eq!(bios.libraries().len(), libraries);
    assert_eq!(bios.kernel().thread_ids().count(), 0);
    let id = bios
        .load_module(&mut memory, &irx(&[imm(9, 0, 2, 7), JR_RA, 0], &[]))
        .unwrap();
    assert_eq!(id, 1); // Failed linking did not consume a published module ID.
    let tid = bios.start_module(&mut memory, id, &[]).unwrap();
    finish(&mut bios, &mut memory, tid);
    assert_eq!(
        bios.module_status(id).unwrap().state,
        ModuleState::Returned(7)
    );
}

#[test]
fn shared_heap_module_and_stack_never_overlap_and_real_thread_return_reclaims_stack() {
    let (mut memory, mut bios, sysmem) = setup();
    let rpc_heap = sysmem.clone();
    let rpc = rpc_heap.allocate_block(AllocationMode::First, 1).unwrap();
    let module_id = bios
        .load_module(&mut memory, &irx(&[JR_RA, 0], &[]))
        .unwrap();
    let module = bios.module_status(module_id).unwrap();
    write(&mut memory, CODE, &[JR_RA, 0]);
    let tid = create(&mut bios, &mut memory, CODE, k::TH_C | k::TH_CLEAR_STACK);
    let stack = bios.kernel().thread_status(tid).unwrap().config;
    let mut blocks = [
        rpc,
        Block {
            address: module.base,
            size: module.size,
        },
        Block {
            address: stack.stack_base,
            size: stack.stack_size,
        },
    ];
    blocks.sort_by_key(|b| b.address);
    assert!(
        blocks
            .windows(2)
            .all(|p| p[0].address + p[0].size <= p[1].address)
    );
    assert_eq!(sysmem.snapshot().allocations.len(), 3);
    assert_eq!(
        memory.read(0x1c00_0000 | stack.stack_base, 4).unwrap(),
        &[255; 4]
    );
    bios.start_thread(tid, 0).unwrap();
    finish(&mut bios, &mut memory, tid);
    assert_eq!(
        memory
            .read(0x1c00_0000 | stack.stack_base, stack.stack_size as usize)
            .unwrap(),
        vec![0; stack.stack_size as usize]
    );
    assert_eq!(sysmem.snapshot().allocations.len(), 2);
    assert_eq!(rpc_heap.free(rpc.address), 0);
    assert_eq!(bios.sysmem().allocate(1), Some(rpc.address));
    assert_eq!(
        bios.module_status(module_id).unwrap().state,
        ModuleState::Loaded
    );
}

#[test]
fn overwritten_native_jr_or_delay_word_faults_before_invocation_and_stays_faulted() {
    for (offset, replacement) in [(0, imm(9, 0, 2, 1)), (4, imm(9, 0, 2, 2))] {
        let (mut memory, mut bios, _) = setup();
        let native = target(&bios, *b"thbase\0\0", 20);
        start(
            &mut bios,
            &mut memory,
            &[
                mov(16, 31),
                jal(native),
                0,
                imm(0x2b, 0, 2, OUT as u16),
                ret()[0],
                ret()[1],
            ],
        );
        write(&mut memory, native + offset, &[replacement]);
        let mut fault = None;
        for _ in 0..10 {
            match bios.step(&mut memory) {
                Ok(step) => assert!(step.native_call.is_none()),
                Err(error) => {
                    fault = Some(error);
                    break;
                }
            }
        }
        assert!(matches!(
            fault,
            Some(Error::Invalid("native BIOS thunk was overwritten"))
        ));
        assert_eq!(read(&memory, OUT), SENTINEL);
        assert!(matches!(bios.step(&mut memory), Err(Error::Faulted)));
    }
}

#[test]
fn no_resident_return_reclaims_image_args_and_stack_but_preserves_full_result_receipt() {
    for value in [1, 5, -7] {
        let (mut memory, mut bios, sysmem) = setup();
        let bytes = irx(&[imm(9, 0, 2, value as i16 as u16), JR_RA, 0], &[]);
        let id = bios.load_module(&mut memory, &bytes).unwrap();
        let base = bios.module_status(id).unwrap().base;
        let tid = bios
            .start_module(&mut memory, id, &[b"module-name", b"argument"])
            .unwrap();
        let trace = finish(&mut bios, &mut memory, tid);
        assert!(trace.iter().any(|s| s.module_return == Some((id, value))));
        assert!(bios.module_status(id).is_none());
        assert_eq!(bios.module_statuses().count(), 0);
        assert!(sysmem.snapshot().allocations.is_empty());
        assert_eq!(bios.module_return(id), Some(value));
        assert_eq!(bios.take_module_return(id), Some(value));
        assert_eq!(bios.module_return(id), None);
        assert_eq!(bios.take_module_return(id), None);
        let next = bios
            .load_module(&mut memory, &irx(&[JR_RA, 0], &[]))
            .unwrap();
        assert_eq!(bios.module_status(next).unwrap().base, base);
        assert_ne!(next, id);
    }
}

fn nonresident_provider(bios: &Bios, wait: bool) -> Vec<u8> {
    let register = target(bios, *b"loadcore", 6);
    let mut code = vec![
        mov(16, 31),
        imm(15, 0, 4, 4),
        imm(13, 4, 4, 0x140),
        jal(register),
        0,
        imm(0x2b, 0, 2, OUT as u16),
    ];
    if wait {
        code.extend([
            imm(0x23, 0, 8, PARAMS as u16),
            0,
            imm(4, 8, 0, (-3i16) as u16),
            0,
        ]);
    }
    code.extend([imm(9, 0, 2, 5), ret()[0], ret()[1]]);
    let mut bytes = irx(&code, &[6]); // An actual linked import will be unlinked.
    put(&mut bytes, 0x80 + 0x80, JR_RA);
    put(&mut bytes, 0x80 + 0x140, 0x41c0_0000);
    half(&mut bytes, 0x80 + 0x148, 0x101);
    bytes[0x80 + 0x14c..0x80 + 0x154].copy_from_slice(b"gone_lib");
    put(&mut bytes, 0x80 + 0x154, 0x40080); // First canonical Sysmem image's code.
    bytes
}

#[test]
fn no_resident_unregisters_its_real_export_and_restores_own_import_stubs() {
    let (mut memory, mut bios, sysmem) = setup();
    let input = nonresident_provider(&bios, false);
    let id = bios.load_module(&mut memory, &input).unwrap();
    let base = bios.module_status(id).unwrap().base;
    assert_eq!(base, 0x40000);
    assert_ne!(read(&memory, base + 0x114), JR_RA);
    let tid = bios.start_module(&mut memory, id, &[]).unwrap();
    until_call(&mut bios, &mut memory, *b"loadcore", 6);
    assert!(bios.libraries().iter().any(|l| l.name() == *b"gone_lib"));
    finish(&mut bios, &mut memory, tid);
    assert_eq!(read(&memory, OUT), 0);
    assert!(!bios.libraries().iter().any(|l| l.name() == *b"gone_lib"));
    assert_eq!(read(&memory, base + 0x114), JR_RA);
    assert_eq!(read(&memory, base + 0x118), 0x2400_0006);
    assert_eq!(
        memory.read_u16(0x1c00_0000 | (base + 0x10a)).unwrap() & 7,
        0
    );
    assert_eq!(bios.module_return(id), Some(5));
    assert!(sysmem.snapshot().allocations.is_empty());
    let mut client = irx(&[JR_RA, 0], &[0]);
    client[0x18c..0x194].copy_from_slice(b"gone_lib");
    assert!(matches!(
        bios.load_module(&mut memory, &client),
        Err(Error::Link(LinkError::MissingLibrary { .. }))
    ));
}

#[test]
fn no_resident_with_live_linked_client_fails_before_unpublishing_or_freeing_code() {
    let (mut memory, mut bios, sysmem) = setup();
    write(&mut memory, PARAMS, &[0]);
    let input = nonresident_provider(&bios, true);
    let provider = bios.load_module(&mut memory, &input).unwrap();
    bios.start_module(&mut memory, provider, &[]).unwrap();
    until_call(&mut bios, &mut memory, *b"loadcore", 6);
    let mut client = irx(&[JR_RA, 0], &[0]);
    client[0x18c..0x194].copy_from_slice(b"gone_lib");
    let client_id = bios.load_module(&mut memory, &client).unwrap();
    let before = sysmem.snapshot();
    write(&mut memory, PARAMS, &[1]);
    let mut error = None;
    for _ in 0..100 {
        if let Err(e) = bios.step(&mut memory) {
            error = Some(e);
            break;
        }
    }
    assert!(matches!(
        error,
        Some(Error::Invalid("NO_RESIDENT image still has linked clients"))
    ));
    assert_eq!(sysmem.snapshot(), before);
    assert!(bios.module_status(provider).is_some());
    assert_eq!(
        bios.module_status(client_id).unwrap().state,
        ModuleState::Loaded
    );
    assert!(bios.libraries().iter().any(|l| l.name() == *b"gone_lib"));
    assert_eq!(bios.module_return(provider), None);
}

#[test]
fn no_resident_does_not_free_a_dormant_thread_entry_inside_the_image() {
    let (mut memory, mut bios, sysmem) = setup();
    let bytes = irx(&[imm(9, 0, 2, 1), JR_RA, 0], &[]);
    let id = bios.load_module(&mut memory, &bytes).unwrap();
    let base = bios.module_status(id).unwrap().base;
    let other = create(&mut bios, &mut memory, base + 0x80, k::TH_C);
    bios.start_module(&mut memory, id, &[]).unwrap();
    let before = sysmem.snapshot();
    let mut error = None;
    for _ in 0..30 {
        if let Err(e) = bios.step(&mut memory) {
            error = Some(e);
            break;
        }
    }
    assert!(matches!(
        error,
        Some(Error::Invalid(
            "NO_RESIDENT image still has thread references"
        ))
    ));
    assert_eq!(sysmem.snapshot(), before);
    assert_eq!(
        bios.kernel().thread_status(other).unwrap().state,
        ThreadState::Dormant
    );
    assert!(bios.module_status(id).is_some());
}

#[test]
fn no_resident_does_not_free_code_with_a_registered_interrupt_callback() {
    let (mut memory, mut bios, sysmem) = setup();
    let register = target(&bios, *b"intrman\0", 4);
    let mut bytes = irx(
        &[
            mov(16, 31),
            imm(9, 0, 4, 4),
            imm(9, 0, 5, 1),
            imm(15, 0, 6, 4),
            imm(13, 6, 6, 0x80),
            imm(9, 0, 7, 0),
            jal(register),
            0,
            imm(9, 0, 2, 1),
            ret()[0],
            ret()[1],
        ],
        &[],
    );
    put(&mut bytes, 0x80 + 0x80, JR_RA);
    let id = bios.load_module(&mut memory, &bytes).unwrap();
    bios.start_module(&mut memory, id, &[]).unwrap();
    let before = sysmem.snapshot();
    let mut error = None;
    for _ in 0..60 {
        if let Err(e) = bios.step(&mut memory) {
            error = Some(e);
            break;
        }
    }
    assert!(matches!(
        error,
        Some(Error::Invalid(
            "NO_RESIDENT image still has interrupt callbacks"
        ))
    ));
    assert!(bios.interrupts().handler(4).is_some());
    assert_eq!(sysmem.snapshot(), before);
    assert!(bios.module_status(id).is_some());
}

#[test]
fn no_resident_checks_actual_waiting_pc_even_when_a_thread_started_outside_image() {
    let (mut memory, mut bios, sysmem) = setup();
    let sleep = target(&bios, *b"thbase\0\0", 24);
    let mut bytes = irx(&[imm(9, 0, 2, 1), JR_RA, 0], &[]);
    put(&mut bytes, 0x80 + 0x80, jal(sleep));
    let id = bios.load_module(&mut memory, &bytes).unwrap();
    let base = bios.module_status(id).unwrap().base;
    write(&mut memory, CODE, &[jal(base + 0x80), 0]);
    let other = create(&mut bios, &mut memory, CODE, k::TH_C);
    bios.start_thread(other, 0).unwrap();
    until_call(&mut bios, &mut memory, *b"thbase\0\0", 24);
    assert!(matches!(
        bios.kernel().thread_status(other).unwrap().state,
        ThreadState::Waiting(_)
    ));
    bios.start_module(&mut memory, id, &[]).unwrap();
    let before = sysmem.snapshot();
    let mut error = None;
    for _ in 0..30 {
        if let Err(e) = bios.step(&mut memory) {
            error = Some(e);
            break;
        }
    }
    assert!(matches!(
        error,
        Some(Error::Invalid(
            "NO_RESIDENT image still has thread references"
        ))
    ));
    assert_eq!(sysmem.snapshot(), before);
    assert!(bios.module_status(id).is_some());
}
