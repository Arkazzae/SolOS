//! PADMAN-style native imports executed by IRX, through real timer/IRQ hardware.
use ps2::{
    Memory, Ps2,
    iop::Bus,
    iop_bios::{INTERRUPT_RETURN, INTERRUPT_STACK, ModuleState},
    iop_hle::IopHle,
    iop_kernel::{ThreadState, WaitReason},
};
const N: u32 = 3;
const GP: u32 = 0x800;
const HANDLER: u32 = 0x300;
const EVENT: u32 = 0x900;
const TIMER: u32 = 0x904;
const IRQ: u32 = 0x908;
const REGISTER: u32 = 0x90c;
const COUNT: u32 = 0x920;
const LOG: u32 = 0x940;
const PHASE: u32 = 0x980;
const BITS1: u32 = 0x984;
const BITS2: u32 = 0x988;
const RET1: u32 = 0x98c;
const RET2: u32 = 0x990;
const FREED: u32 = 0x994;
const RELEASED: u32 = 0x998;
const TIMER_ID: u32 = 0x4bf8_0148;
const TIMER_IRQ: u32 = 1 << 14;
const ALLOC: u32 = 0x514;
const FREE: u32 = 0x51c;
const MODE: u32 = 0x524;
const COUNTER: u32 = 0x52c;
const COMPARE: u32 = 0x534;
const INTRCODE: u32 = 0x53c;
const REGISTER_IRQ: u32 = 0x594;
const RELEASE_IRQ: u32 = 0x59c;
const ENABLE_IRQ: u32 = 0x5a4;
const CREATE_EVENT: u32 = 0x614;
const ISET_EVENT: u32 = 0x61c;
const WAIT_EVENT: u32 = 0x624;
fn put(b: &mut [u8], at: usize, value: u32) {
    b[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(b: &mut [u8], at: usize, value: u16) {
    b[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn imm(op: u32, rs: u32, rt: u32, n: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(n as u16)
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
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(address: u32) -> u32 {
    0x0c00_0000 | address >> 2
}
fn mfc0(rt: u32, rd: u32) -> u32 {
    0x4000_0000 | rt << 16 | rd << 11
}
fn irx() -> Vec<u8> {
    let mut code = vec![
        mov(23, 31),
        imm(9, 0, 4, 4),
        imm(9, 0, 5, 32),
        imm(9, 0, 6, 1),
        jal(ALLOC),
        0,
        mov(16, 2),
        save(2, TIMER),
        mov(4, 16),
        jal(INTRCODE),
        0,
        mov(17, 2),
        save(2, IRQ),
        ptr(4, 0x700),
        jal(CREATE_EVENT),
        0,
        mov(18, 2),
        save(2, EVENT),
        mov(4, 17),
        imm(9, 0, 5, 1),
        ptr(6, HANDLER),
        ptr(7, LOG),
        jal(REGISTER_IRQ),
        0,
        save(2, REGISTER),
    ];
    for (target, value) in [(MODE, 0), (COMPARE, N), (COUNTER, 0), (MODE, 0x15a)] {
        code.extend([mov(4, 16), imm(9, 0, 5, value as i32), jal(target), 0]);
    }
    code.extend([
        mov(4, 17),
        jal(ENABLE_IRQ),
        0,
        imm(9, 0, 8, 1),
        save(8, PHASE),
    ]);
    for (bits, result, phase) in [(BITS1, RET1, 2), (BITS2, RET2, 3)] {
        code.extend([
            mov(4, 18),
            imm(9, 0, 5, 1),
            imm(9, 0, 6, 0x10),
            ptr(7, bits),
            jal(WAIT_EVENT),
            0,
            save(2, result),
            imm(9, 0, 8, phase),
            save(8, PHASE),
        ]);
    }
    code.extend([
        mov(4, 17),
        jal(RELEASE_IRQ),
        0,
        save(2, RELEASED),
        mov(4, 16),
        jal(FREE),
        0,
        save(2, FREED),
        imm(9, 0, 2, 0),
        23 << 21 | 8,
        0,
    ]);
    assert!(code.len() * 4 < HANDLER as usize);
    let handler = vec![
        imm(0x2b, 4, 4, 0),
        imm(0x2b, 4, 28, 4),
        imm(0x2b, 4, 29, 8),
        mfc0(8, 12),
        0,
        imm(0x2b, 4, 8, 12),
        mfc0(8, 13),
        0,
        imm(0x2b, 4, 8, 16),
        imm(0x2b, 4, 31, 20),
        load(8, COUNT),
        0,
        imm(9, 8, 8, 1),
        save(8, COUNT),
        load(4, EVENT),
        imm(9, 0, 5, 1),
        jal(ISET_EVENT),
        0,
        save(2, LOG + 24),
        load(31, LOG + 20),
        0,
        imm(9, 0, 2, 1),
        0x03e0_0008,
        0,
    ];
    const LOAD: usize = 0x100;
    const INFO: usize = 0x900;
    const SH: usize = 0x940;
    const REL: usize = 0x9c0;
    let mut rels = Vec::new();
    for (start, c) in [(0, &code), (HANDLER, &handler)] {
        for (i, &w) in c.iter().enumerate() {
            if w >> 26 == 3 {
                rels.push((start + i as u32 * 4, 4));
            }
        }
    }
    let mut b = vec![0; REL + rels.len() * 8];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut b, 16, 0xff80);
    half(&mut b, 18, 8);
    put(&mut b, 20, 1);
    put(&mut b, 28, 52);
    put(&mut b, 32, SH as u32);
    for (at, v) in [(40, 52), (42, 32), (44, 2), (46, 40), (48, 2)] {
        half(&mut b, at, v);
    }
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
        0x800,
        0xa00,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut b, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0, GP, 0x700, 0x100, 0x200]
        .into_iter()
        .enumerate()
    {
        put(&mut b, INFO + i * 4, v);
    }
    for (start, c) in [(0, code), (HANDLER, handler)] {
        for (i, w) in c.into_iter().enumerate() {
            put(&mut b, LOAD + start as usize + i * 4, w);
        }
    }
    for (at, name, version, ordinals) in [
        (0x500, *b"timrman\0", 0x103, &[4u16, 6, 7, 9, 11, 16][..]),
        (0x580, *b"intrman\0", 0x102, &[4u16, 5, 6][..]),
        (0x600, *b"thevent\0", 0x101, &[4u16, 7, 10][..]),
    ] {
        put(&mut b, LOAD + at, 0x41e0_0000);
        half(&mut b, LOAD + at + 8, version);
        b[LOAD + at + 12..LOAD + at + 20].copy_from_slice(&name);
        for (i, &o) in ordinals.iter().enumerate() {
            put(&mut b, LOAD + at + 20 + i * 8, 0x03e0_0008);
            put(&mut b, LOAD + at + 24 + i * 8, 0x2400_0000 | u32::from(o));
        }
    }
    put(&mut b, LOAD + 0x700, 2); // EA_MULTI; initially no event bits.
    put(&mut b, SH + 44, 9);
    put(&mut b, SH + 56, REL as u32);
    put(&mut b, SH + 60, rels.len() as u32 * 8);
    put(&mut b, SH + 76, 8);
    for (i, (offset, kind)) in rels.into_iter().enumerate() {
        put(&mut b, REL + i * 8, offset);
        put(&mut b, REL + i * 8 + 4, kind);
    }
    b
}
fn word(memory: &Memory, base: u32, offset: u32) -> u32 {
    memory.read_u32(0x1c00_0000 | (base + offset)).unwrap()
}
struct Machine {
    memory: Memory,
    hle: IopHle,
    module: u32,
    thread: u32,
    base: u32,
}
impl Machine {
    fn new() -> Self {
        let mut memory = Memory::new();
        let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
        let module = hle.load_module(&mut memory, &irx()).unwrap();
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
        word(&self.memory, self.base, offset)
    }
    fn step(&mut self) {
        self.hle.advance_bios(&mut self.memory, 1).unwrap();
    }
    fn waiting(&self) -> bool {
        self.hle
            .bios()
            .kernel()
            .thread_status(self.thread)
            .is_ok_and(|s| matches!(s.state, ThreadState::Waiting(WaitReason::Event { .. })))
    }
    fn until_wait(&mut self, phase: u32) {
        for _ in 0..500 {
            self.step();
            if self.get(PHASE) == phase && self.waiting() {
                return;
            }
        }
        panic!("phase{phase} waiter not reached");
    }
    fn line(&mut self) {
        self.memory.iop_blank(false, false);
        self.memory.iop_blank(false, true);
    }
    fn until_returned(&mut self) {
        for _ in 0..500 {
            self.step();
            if self.hle.bios().module_status(self.module).unwrap().state == ModuleState::Returned(0)
            {
                return;
            }
        }
        panic!("IRX did not finish");
    }
    fn check_irq(&self) {
        assert_eq!(self.get(LOG), self.base + LOG);
        assert_eq!(self.get(LOG + 4), self.base + GP);
        assert!(INTERRUPT_STACK.contains(&self.get(LOG + 8)));
        assert_eq!(self.get(LOG + 12) & 0x3f, 4); // Real CPU exception IEc0/IEp1.
        assert_eq!(self.get(LOG + 16) & 0x7c, 0);
        // Intrman's actual INTC ACK precedes the handler; the live IP2 level
        // has deasserted by this later MFC0, while ExcCode/exception SR remain.
        assert_eq!(self.get(LOG + 16) & 0x400, 0);
        assert_eq!(self.get(LOG + 20), INTERRUPT_RETURN);
        assert_eq!(self.get(LOG + 24), 0);
    }
}

#[test]
fn actual_padman_irx_timer_line_irq_executes_handler_and_wakes_twice_after_real_ack() {
    let mut m = Machine::new();
    m.until_wait(1);
    assert_eq!(m.get(TIMER), TIMER_ID);
    assert_eq!(m.get(IRQ), 14);
    assert_eq!(m.get(REGISTER), 0);
    assert_eq!(
        m.memory.iop_hardware.timers.snapshot(3).unwrap().mode & 0x63ff,
        0x15a
    );
    assert_eq!(m.get(COUNT), 0);
    for n in 1..N {
        m.line();
        for _ in 0..8 {
            m.step();
        }
        assert_eq!(m.memory.iop_hardware.timers.snapshot(3).unwrap().count, n);
        assert_eq!(m.memory.iop_hardware.interrupt_status & TIMER_IRQ, 0);
        assert_eq!(m.get(COUNT), 0);
        assert!(m.waiting());
    }
    m.line();
    assert_ne!(m.memory.iop_hardware.interrupt_status & TIMER_IRQ, 0);
    assert_eq!(m.get(COUNT), 0);
    m.until_wait(2);
    m.check_irq();
    assert_eq!(m.get(COUNT), 1);
    assert_eq!(m.get(BITS1), 1);
    assert_eq!(m.get(RET1), 0);
    assert_eq!(m.memory.iop_hardware.interrupt_status & TIMER_IRQ, 0); // Actual Intrman ACK.
    for _ in 0..N - 1 {
        m.line();
        for _ in 0..8 {
            m.step();
        }
        assert_eq!(m.get(COUNT), 1);
    }
    m.line();
    m.until_returned();
    m.check_irq();
    assert_eq!(m.get(COUNT), 2);
    assert_eq!(m.get(BITS2), 1);
    assert_eq!(m.get(RET2), 0);
    assert_eq!(m.get(FREED), 0);
    assert_eq!(m.get(RELEASED), 0);
    assert_eq!(m.memory.iop_hardware.interrupt_mask & TIMER_IRQ, 0);
    assert_eq!(
        m.memory.iop_hardware.timers.snapshot(3).unwrap().irq_events,
        2
    );
}

#[test]
fn masked_irq_keeps_waiter_asleep_while_counter_runs_then_delivers_pending_real_irq() {
    let mut m = Machine::new();
    m.until_wait(1);
    let mask = m.memory.iop_hardware.interrupt_mask;
    Bus::write32(&mut m.memory, 0x1f80_1074, mask & !TIMER_IRQ).unwrap();
    for _ in 0..N {
        m.line();
    }
    assert_ne!(m.memory.iop_hardware.interrupt_status & TIMER_IRQ, 0);
    for _ in 0..2 {
        m.line();
    }
    for _ in 0..100 {
        m.step();
    }
    assert_eq!(m.get(COUNT), 0);
    assert!(m.waiting());
    assert_eq!(m.memory.iop_hardware.timers.snapshot(3).unwrap().count, 2);
    Bus::write32(&mut m.memory, 0x1f80_1074, mask).unwrap();
    m.until_wait(2);
    m.check_irq();
    assert_eq!(m.get(COUNT), 1);
    // The two masked line pulses were retained; one further pulse is enough.
    m.line();
    m.until_returned();
    assert_eq!(m.get(COUNT), 2);
}

fn ee_elf() -> Vec<u8> {
    let mut b = vec![0; 0x10c];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut b, 16, 2);
    half(&mut b, 18, 8);
    put(&mut b, 20, 1);
    put(&mut b, 24, 0x1000);
    put(&mut b, 28, 52);
    half(&mut b, 40, 52);
    half(&mut b, 42, 32);
    half(&mut b, 44, 1);
    for (i, v) in [1, 0x100, 0x1000, 0x1000, 12, 12, 5, 4]
        .into_iter()
        .enumerate()
    {
        put(&mut b, 52 + i * 4, v);
    }
    put(&mut b, 0x104, 0x0800_0400);
    b
}
fn public_machine() -> (Ps2, u32, u32) {
    let mut m = Ps2::boot_elf(&ee_elf(), b"host.elf\0").unwrap();
    let id = m.load_iop_module(&irx()).unwrap();
    let base = m.iop_hle().unwrap().bios().module_status(id).unwrap().base;
    m.start_iop_module(id, &[]).unwrap();
    (m, id, base)
}

#[test]
fn public_ps2_bulk_and_stepped_clocks_execute_identical_video_driven_timer_callbacks() {
    let (mut bulk, id, base) = public_machine();
    let (mut stepped, sid, sbase) = public_machine();
    assert_eq!((id, base), (sid, sbase));
    const TICKS: u64 = 240_000;
    bulk.advance_clocks(TICKS).unwrap();
    for _ in 0..TICKS {
        stepped.advance_clocks(1).unwrap();
    }
    for m in [&bulk, &stepped] {
        assert_eq!(
            m.iop_hle().unwrap().bios().module_status(id).unwrap().state,
            ModuleState::Returned(0)
        );
        assert_eq!(word(m.memory(), base, TIMER), TIMER_ID);
        assert_eq!(word(m.memory(), base, COUNT), 2);
        assert!(m.video_timing().lines() >= u64::from(N * 2));
        assert_eq!(
            m.memory()
                .iop_hardware
                .timers
                .snapshot(3)
                .unwrap()
                .irq_events,
            2
        );
    }
    assert_eq!(
        bulk.memory().read(0x1c00_0000 | base, 0xa00).unwrap(),
        stepped.memory().read(0x1c00_0000 | base, 0xa00).unwrap()
    );
    for i in 0..6 {
        assert_eq!(
            bulk.memory().iop_hardware.timers.snapshot(i),
            stepped.memory().iop_hardware.timers.snapshot(i)
        );
    }
    assert_eq!(bulk.video_timing().lines(), stepped.video_timing().lines());
    assert_eq!(
        bulk.memory().iop_hardware.interrupt_status,
        stepped.memory().iop_hardware.interrupt_status
    );
}
