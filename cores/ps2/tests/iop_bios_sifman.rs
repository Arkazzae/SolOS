//! Actual IRX imports, source DMA, physical IRQ entry, guest callback and RFE.
use ps2::{
    Memory,
    iop::Bus,
    iop_bios::{INTERRUPT_STACK, ModuleState},
    iop_hle::{
        BOOT_END, COMMAND_BUFFER, COMMAND_INITIALIZED, IopHle, RebootPhase, SIF_INITIALIZED,
    },
    iop_kernel::{ThreadState, WaitReason},
    sif_rpc::CMD_RESET,
};

const GP: u32 = 0x800;
const CALLBACK: u32 = 0x400;
const DESCRIPTORS: u32 = 0x900;
const SOURCE: u32 = 0xa00;
const LOG: u32 = 0x1100;
const COUNT: u32 = 0x1200;
const ORDER: u32 = 0x1210;
const SEMA: u32 = 0x1240;
const INIT: u32 = 0x1244;
const DONE: u32 = 0x1248;
const MARK: u32 = 0x124c;
const OUTPUT: u32 = 0x1280;
const BEFORE_REGISTERS: u32 = 0x1300;
const AFTER_REGISTERS: u32 = 0x1380;
const EE_DEST: u32 = 0x300000;
const DMA9_CHCR: u32 = 0x1f80_1528;
const DICR2: u32 = 0x1f80_1574;
const JR_RA: u32 = 0x03e0_0008;

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn half(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
fn imm(op: u32, rs: u32, rt: u32, n: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(n as u16)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn ptr(rt: u32, offset: u32) -> u32 {
    imm(9, 28, rt, offset as i32 - GP as i32)
}
fn load(rt: u32, offset: u32) -> u32 {
    imm(0x23, 28, rt, offset as i32 - GP as i32)
}
fn save(rt: u32, offset: u32) -> u32 {
    imm(0x2b, 28, rt, offset as i32 - GP as i32)
}
fn jal(offset: u32) -> u32 {
    0x0c00_0000 | offset >> 2
}
fn mfc0(rt: u32, rd: u32) -> u32 {
    0x4000_0000 | rt << 16 | rd << 11
}
const SIF_INIT: u32 = 0x614;
const SIF_CHECK: u32 = 0x61c;
const SIF_DMA: u32 = 0x624;
const CREATE_SEMA: u32 = 0x694;
const WAIT_SEMA: u32 = 0x69c;
const ISIGNAL_SEMA: u32 = 0x6a4;

#[derive(Clone, Copy)]
enum Mode {
    Wait,
    PendingLoad,
    Branch,
}
struct Fixture {
    bytes: Vec<u8>,
    boundary: u32,
}

fn request(code: &mut Vec<u32>, descriptor: u32, log: u32) {
    code.extend([
        ptr(4, descriptor),
        imm(9, 0, 5, 1),
        ptr(6, CALLBACK),
        ptr(7, log),
        jal(SIF_DMA),
        0,
    ]);
}
fn fixture(mode: Mode, two_callbacks: bool, callback_enqueues: bool) -> Fixture {
    let mut entry = vec![
        mov(23, 31),
        jal(SIF_INIT),
        0,
        jal(SIF_CHECK),
        0,
        save(2, INIT),
        ptr(4, 0xe00),
        jal(CREATE_SEMA),
        0,
        save(2, SEMA),
    ];
    request(&mut entry, DESCRIPTORS, LOG);
    if two_callbacks {
        request(&mut entry, DESCRIPTORS + 16, LOG + 0x40);
    }
    entry.extend([
        imm(9, 0, 8, 0x1234),
        imm(9, 0, 9, 0x5678),
        8 << 21 | 0x11, // MTHI t0.
        9 << 21 | 0x13, // MTLO t1.
        save(29, OUTPUT + 16),
    ]);
    let boundary;
    match mode {
        Mode::Wait => {
            entry.extend([load(4, SEMA), 0, jal(WAIT_SEMA), 0, save(2, OUTPUT)]);
            boundary = 0;
        }
        Mode::PendingLoad => {
            entry.extend([imm(9, 0, 10, 0x7777), imm(9, 0, 11, 1)]);
            entry.extend((0..32).map(|r| save(r, BEFORE_REGISTERS + r * 4)));
            entry.push(save(11, MARK));
            boundary = entry.len() as u32 * 4;
            entry.extend([load(10, SOURCE), save(10, OUTPUT)]);
        }
        Mode::Branch => {
            entry.push(imm(9, 0, 11, 1));
            entry.extend((0..32).map(|r| save(r, BEFORE_REGISTERS + r * 4)));
            entry.push(save(11, MARK));
            boundary = entry.len() as u32 * 4;
            entry.extend([
                imm(4, 0, 0, 2),
                imm(9, 0, 10, 0x3344),
                imm(9, 0, 10, 0x7777),
                save(10, OUTPUT),
            ]);
        }
    }
    if !matches!(mode, Mode::Wait) {
        entry.extend((0..32).map(|r| save(r, AFTER_REGISTERS + r * 4)));
    }
    entry.extend([
        save(8, OUTPUT + 4),
        save(9, OUTPUT + 8),
        save(28, OUTPUT + 12),
        11 << 11 | 0x10, // MFHI t3.
        save(11, OUTPUT + 20),
        12 << 11 | 0x12, // MFLO t4.
        save(12, OUTPUT + 24),
        imm(9, 0, 8, 1),
        save(8, DONE),
        imm(9, 0, 2, 0),
        23 << 21 | 8,
        0,
    ]);
    assert!(entry.len() * 4 < CALLBACK as usize);

    let mut callback = vec![
        imm(0x2b, 4, 4, 0),
        imm(0x2b, 4, 28, 4),
        imm(0x2b, 4, 29, 8),
        mfc0(8, 12),
        0,
        imm(0x2b, 4, 8, 12),
        mfc0(8, 14),
        0,
        imm(0x2b, 4, 8, 16),
        mfc0(8, 13),
        0,
        imm(0x2b, 4, 8, 20),
        imm(0x2b, 4, 31, 24),
        mov(16, 4),
        load(8, COUNT),
        0,
        imm(9, 8, 9, 1),
        save(9, COUNT),
        8 << 16 | 8 << 11 | 2 << 6, // SLL t0,t0,2.
        ptr(10, ORDER),
        10 << 21 | 8 << 16 | 10 << 11 | 0x21,
        imm(0x2b, 10, 4, 0),
    ];
    if callback_enqueues {
        // Only callback 1 enqueues another bank. In particular, callback 2
        // must return through RFE before this new bank may take the channel.
        callback.push(ptr(8, LOG));
        let branch = callback.len();
        callback.extend([0, 0]);
        request(&mut callback, DESCRIPTORS + 32, LOG + 0x80);
        let after = callback.len();
        callback[branch] = imm(5, 16, 8, (after - branch - 1) as i32);
    }
    // The last callback wakes a genuinely blocked module-entry thread. Other
    // callbacks preserve the zero-token wait rather than manufacture a return.
    let final_log = LOG
        + if callback_enqueues {
            0x80
        } else if two_callbacks {
            0x40
        } else {
            0
        };
    callback.push(ptr(8, final_log));
    let branch = callback.len();
    callback.extend([0, 0, load(4, SEMA), 0, jal(ISIGNAL_SEMA), 0]);
    callback.push(imm(0x2b, 16, 2, 28));
    let after = callback.len();
    callback[branch] = imm(5, 16, 8, (after - branch - 1) as i32);
    callback.extend([
        imm(0x23, 16, 31, 24),
        0x0000_0011, // MTHI zero; also the RA load-delay instruction.
        0x0000_0013, // MTLO zero.
    ]);
    // Every writable GPR except the return address is deliberately clobbered.
    // There are no further guest memory accesses requiring the callback SP/GP.
    callback.extend((1..31).map(|r| imm(9, 0, r, 0x5000 + r as i32)));
    callback.extend([JR_RA, imm(9, 0, 9, 0xeeee)]);
    assert!(CALLBACK as usize + callback.len() * 4 < 0x600);

    const LOAD: usize = 0x100;
    const INFO: usize = 0x1100;
    const SH: usize = 0x1140;
    const REL: usize = 0x11c0;
    let mut rels = Vec::new();
    for (start, code) in [(0, &entry), (CALLBACK, &callback)] {
        for (i, &instruction) in code.iter().enumerate() {
            if instruction >> 26 == 3 {
                rels.push((start + i as u32 * 4, 4));
            }
        }
    }
    for i in 0..3 {
        rels.push((DESCRIPTORS + i * 16, 2));
    }
    let mut bytes = vec![0; REL + rels.len() * 8];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 28, 52);
    put(&mut bytes, 32, SH as u32);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 2);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 2);
    for (i, v) in [
        0x7000_0080,
        INFO as u32,
        0,
        0,
        24,
        24,
        4,
        4,
        1,
        LOAD as u32,
        0,
        0,
        0x1000,
        0x1400,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut bytes, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0, GP, 0x800, 0x800, 0x400]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, INFO + i * 4, v);
    }
    for (start, code) in [(0, entry), (CALLBACK, callback)] {
        for (i, v) in code.into_iter().enumerate() {
            put(&mut bytes, LOAD + start as usize + i * 4, v);
        }
    }
    for (at, name, ordinals) in [
        (0x600, *b"sifman\0\0", [5, 29, 32]),
        (0x680, *b"thsemap\0", [4, 8, 7]),
    ] {
        put(&mut bytes, LOAD + at, 0x41e0_0000);
        half(&mut bytes, LOAD + at + 8, 0x101);
        bytes[LOAD + at + 12..LOAD + at + 20].copy_from_slice(&name);
        for (i, ordinal) in ordinals.into_iter().enumerate() {
            put(&mut bytes, LOAD + at + 20 + i * 8, JR_RA);
            put(&mut bytes, LOAD + at + 24 + i * 8, 0x2400_0000 | ordinal);
        }
    }
    for i in 0..3 {
        for (n, v) in [
            SOURCE,
            EE_DEST + i * 16,
            16,
            if i == 0 && two_callbacks { 0 } else { 4 },
        ]
        .into_iter()
        .enumerate()
        {
            put(
                &mut bytes,
                LOAD + DESCRIPTORS as usize + i as usize * 16 + n * 4,
                v,
            );
        }
    }
    for i in 0..4 {
        put(
            &mut bytes,
            LOAD + SOURCE as usize + i * 4,
            0x1234_5678 + i as u32,
        );
    }
    put(&mut bytes, LOAD + 0xe0c, 1); // initial=0, max=1 semaphore.
    put(&mut bytes, SH + 44, 9);
    put(&mut bytes, SH + 56, REL as u32);
    put(&mut bytes, SH + 60, rels.len() as u32 * 8);
    put(&mut bytes, SH + 76, 8);
    for (i, (offset, kind)) in rels.into_iter().enumerate() {
        put(&mut bytes, REL + i * 8, offset);
        put(&mut bytes, REL + i * 8 + 4, kind);
    }
    Fixture { bytes, boundary }
}

struct Machine {
    memory: Memory,
    hle: IopHle,
    module: u32,
    thread: u32,
    base: u32,
}
impl Machine {
    fn new(fixture: &Fixture) -> Self {
        let mut memory = Memory::new();
        let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
        memory.write_u32(0x1000_e000, 1).unwrap();
        let module = hle.load_module(&mut memory, &fixture.bytes).unwrap();
        let base = hle.bios().module_status(module).unwrap().base;
        let thread = hle.start_module(&mut memory, module, &[]).unwrap();
        Self {
            memory,
            hle,
            module,
            thread,
            base,
        }
    }
    fn get(&self, offset: u32) -> u32 {
        self.memory
            .read_u32(0x1c00_0000 | (self.base + offset))
            .unwrap()
    }
    fn guest(&mut self) {
        self.hle.advance_bios(&mut self.memory, 1).unwrap();
    }
    fn transport(&mut self) {
        self.memory.advance(1);
        assert_eq!(self.memory.device_error, None);
        self.hle.pump(&mut self.memory, 16).unwrap();
    }
    fn tick(&mut self) {
        self.transport();
        self.guest();
    }
    fn arm(&mut self) {
        self.memory.write_u32(0x1000_e010, 1 << 5).unwrap();
        self.memory.write_u32(0x1000_c000, 0x184).unwrap();
    }
    fn queued_and_blocked(&mut self, requests: u64) {
        for _ in 0..300 {
            self.guest();
            if self.hle.bios().sif_dma().snapshot().requests_submitted == requests
                && matches!(
                    self.hle
                        .bios()
                        .kernel()
                        .thread_status(self.thread)
                        .unwrap()
                        .state,
                    ThreadState::Waiting(WaitReason::Semaphore(_))
                )
            {
                return;
            }
        }
        panic!("guest did not enter the actual semaphore wait");
    }
    fn finish(&mut self) {
        for _ in 0..1000 {
            self.tick();
            if self.hle.bios().module_status(self.module).unwrap().state == ModuleState::Returned(0)
            {
                return;
            }
        }
        panic!(
            "module did not return: {:?}",
            self.hle.bios().sif_dma().snapshot()
        );
    }
    fn assert_callback(&self, index: u32) {
        let log = LOG + index * 0x40;
        assert_eq!(self.get(log), self.base + log);
        assert_eq!(self.get(log + 4), self.base + GP);
        assert!(INTERRUPT_STACK.contains(&self.get(log + 8)));
        assert_eq!(self.get(log + 12) & 0x3f, 4); // Actual exception: IEc0, IEp1.
        assert_eq!(self.get(log + 20) & 0x7c, 0);
        assert_ne!(self.get(log + 20) & 0x400, 0); // Physical IRQ3 -> Cause.IP2.
    }
}

#[test]
fn irx_init_check_and_dma_callback_really_wake_a_semaphore_waiter_in_irq_context() {
    let mut m = Machine::new(&fixture(Mode::Wait, false, false));
    m.queued_and_blocked(1);
    assert_eq!(m.get(INIT), 1);
    assert_eq!(m.get(COUNT), 0);
    let sema = m.get(SEMA);
    assert_eq!(
        m.hle
            .bios()
            .kernel()
            .semaphore_status(sema)
            .unwrap()
            .waiters,
        1
    );
    m.arm();
    m.finish();
    m.assert_callback(0);
    assert_eq!(m.get(COUNT), 1);
    assert_eq!(m.get(ORDER), m.base + LOG);
    assert_eq!(m.get(LOG + 28), 0); // Actual iSignalSema result.
    assert_eq!(m.get(OUTPUT), 0); // Deferred WaitSema completion.
    assert_eq!(m.get(DONE), 1);
    assert_eq!(m.memory.read_u32(EE_DEST).unwrap(), 0x1234_5678);
    let status = m.hle.bios().kernel().semaphore_status(sema).unwrap();
    assert_eq!((status.waiters, status.current), (0, 0));
    assert_eq!(m.hle.bios().sif_dma().snapshot().callbacks_completed, 1);
}

#[test]
fn one_bank_callbacks_are_fifo_and_callback_enqueued_bank_waits_until_both_rfe_returns() {
    let mut m = Machine::new(&fixture(Mode::Wait, true, true));
    m.queued_and_blocked(2);
    m.arm();
    let mut saw_enqueued_inside_irq = false;
    for _ in 0..1500 {
        m.tick();
        let s = m.hle.bios().sif_dma().snapshot();
        if s.requests_submitted == 3 && s.callbacks_completed < 2 {
            saw_enqueued_inside_irq = true;
            assert_eq!(s.active_requests, 0);
            assert_eq!(s.queued_requests, 1);
            assert_eq!(m.memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
        }
        if m.memory.hardware.dma[5].chcr & 0x100 == 0 {
            m.arm();
        }
        if m.hle.bios().module_status(m.module).unwrap().state == ModuleState::Returned(0) {
            break;
        }
    }
    assert!(saw_enqueued_inside_irq);
    assert_eq!(
        m.hle.bios().module_status(m.module).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(m.get(COUNT), 3);
    for i in 0..3 {
        m.assert_callback(i);
        assert_eq!(m.get(ORDER + i * 4), m.base + LOG + i * 0x40);
        assert_eq!(m.memory.read_u32(EE_DEST + i * 16).unwrap(), 0x1234_5678);
    }
    let s = m.hle.bios().sif_dma().snapshot();
    assert_eq!(
        (
            s.requests_submitted,
            s.requests_completed,
            s.callbacks_completed
        ),
        (3, 3, 3)
    );
}

#[test]
fn a_full_real_fifo_cannot_run_callback_or_wake_the_waiter_before_source_acceptance() {
    let mut m = Machine::new(&fixture(Mode::Wait, false, false));
    m.queued_and_blocked(1);
    while m.memory.sif.fifo[0].free() != 0 {
        m.memory.sif.fifo[0].push(&[0]).unwrap();
    }
    for _ in 0..100 {
        m.tick();
    }
    let s = m.hle.bios().sif_dma().snapshot();
    assert_eq!((s.source_bytes_accepted, s.callbacks_completed), (0, 0));
    assert_eq!(s.active_callbacks, 1);
    assert_eq!(m.get(COUNT), 0);
    assert_eq!(m.get(DONE), 0);
    assert!(matches!(
        m.hle.bios().kernel().thread_status(m.thread).unwrap().state,
        ThreadState::Waiting(WaitReason::Semaphore(_))
    ));
    assert_eq!(Bus::read32(&mut m.memory, DICR2).unwrap() & (1 << 26), 0);
    // Remove only the synthetic pre-existing blockage, then allow real DMA.
    m.memory.sif.fifo[0].clear();
    m.arm();
    m.finish();
    m.assert_callback(0);
    assert_eq!(m.get(COUNT), 1);
}

fn pipeline_case(mode: Mode) -> Machine {
    let image = fixture(mode, false, false);
    let mut m = Machine::new(&image);
    for _ in 0..200 {
        m.guest();
        if m.get(MARK) == 1 {
            break;
        }
    }
    assert_eq!(m.get(MARK), 1);
    m.guest(); // Retire exactly the LW or the taken branch before IRQ entry.
    assert_eq!(m.get(OUTPUT), 0);
    m.arm();
    for _ in 0..100 {
        m.transport();
        if m.hle.bios().sif_dma().callbacks_pending() {
            break;
        }
    }
    assert!(m.hle.bios().sif_dma().callbacks_pending());
    assert_eq!(m.get(COUNT), 0);
    m.finish();
    m.assert_callback(0);
    assert_eq!(
        m.get(LOG + 16),
        m.base + image.boundary + if matches!(mode, Mode::Branch) { 0 } else { 4 }
    );
    assert_eq!([m.get(OUTPUT + 4), m.get(OUTPUT + 8)], [0x1234, 0x5678]);
    assert_eq!(m.get(OUTPUT + 12), m.base + GP);
    assert_eq!([m.get(OUTPUT + 20), m.get(OUTPUT + 24)], [0x1234, 0x5678]);
    for register in 0..32 {
        let expected = if register == 10 {
            if matches!(mode, Mode::Branch) {
                0x3344
            } else {
                0x1234_5678
            }
        } else {
            m.get(BEFORE_REGISTERS + register * 4)
        };
        assert_eq!(
            m.get(AFTER_REGISTERS + register * 4),
            expected,
            "GPR {register} changed across the actual IRQ callback"
        );
    }
    m
}

#[test]
fn physical_sif_irq_commits_pending_load_and_restores_gpr_gp_hilo_and_stack() {
    let m = pipeline_case(Mode::PendingLoad);
    assert_eq!(m.get(OUTPUT), 0x1234_5678);
    assert_eq!(m.get(LOG + 20) & 0xc000_0000, 0);
}

#[test]
fn physical_sif_irq_preserves_taken_branch_delay_slot_bd_and_epc() {
    let m = pipeline_case(Mode::Branch);
    assert_eq!(m.get(OUTPUT), 0x3344);
    assert_eq!(m.get(LOG + 20) & 0xc000_0000, 0xc000_0000);
}

#[test]
fn actual_reset_cancels_ready_callback_before_new_firmware_can_execute_it() {
    let mut m = Machine::new(&fixture(Mode::Wait, false, false));
    m.queued_and_blocked(1);
    // An actual disabled IRQ keeps the completed callback pending in its bank.
    Bus::write32(&mut m.memory, 0x1f80_1078, 0).unwrap();
    for _ in 0..30 {
        m.transport();
    }
    assert!(m.hle.bios().sif_dma().callbacks_pending());
    assert_eq!(m.get(COUNT), 0);
    let mut reset = vec![0; 16 + 112];
    put(&mut reset, 0, COMMAND_BUFFER | 0xc000_0000);
    put(&mut reset, 4, 28);
    reset[16] = 104;
    put(&mut reset, 24, CMD_RESET);
    m.memory.load(0x50000, &reset).unwrap();
    for (address, value) in [
        (0x1000_c410, 0x50000),
        (0x1000_c420, 8),
        (0x1000_c400, 0x100),
    ] {
        m.memory.write_u32(address, value).unwrap();
    }
    // Let the second physical channel receive RESET while CPU interrupts are
    // still disabled. Enabling IRQs then gives the native receive dispatcher
    // its normal chance to process RESET before any callback instruction.
    for _ in 0..30 {
        m.transport();
    }
    Bus::write32(&mut m.memory, 0x1f80_1078, 1).unwrap();
    m.hle.pump(&mut m.memory, 16).unwrap();
    for _ in 0..200 {
        m.tick();
        if m.hle.snapshot().reboot_phase == Some(RebootPhase::AwaitPeerAck) {
            break;
        }
    }
    assert_eq!(
        m.hle.snapshot().reboot_phase,
        Some(RebootPhase::AwaitPeerAck),
        "snapshot={:?}; rx={:?}; fifo1={}; EE6={:?}",
        m.hle.snapshot(),
        m.memory.iop_hardware.dma.channels[10],
        m.memory.sif.fifo[1].len(),
        m.memory.hardware.dma[6],
    );
    assert!(!m.hle.bios().sif_dma().callbacks_pending());
    assert_eq!(m.hle.bios().sif_dma().snapshot().callbacks_cancelled, 1);
    assert_eq!(m.hle.bios().sif_dma().snapshot().callbacks_completed, 0);
    assert_eq!(m.memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
    assert_eq!(
        Bus::read32(&mut m.memory, DMA9_CHCR).unwrap() & (1 << 24),
        0
    );
    m.memory
        .write_u32(
            0x1000_f230,
            SIF_INITIALIZED | COMMAND_INITIALIZED | BOOT_END,
        )
        .unwrap();
    for _ in 0..64 {
        m.tick();
        if m.hle.snapshot().reboot_phase.is_none() {
            break;
        }
    }
    assert_eq!(m.hle.snapshot().reboots_completed, 1);
    assert_eq!(m.hle.snapshot().reboot_phase, None);
    assert!(!m.hle.bios().sif_dma().callbacks_pending());
    assert_eq!(m.hle.bios().sif_dma().snapshot().callbacks_completed, 0);
    // Running the fresh native firmware cannot re-enter any cancelled code or
    // restore the obsolete module's checked-out context.
    for _ in 0..32 {
        m.tick();
    }
    assert_eq!(m.get(COUNT), 0);
}
