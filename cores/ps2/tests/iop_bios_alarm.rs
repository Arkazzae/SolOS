//! Threadman alarms (SetAlarm / CancelAlarm) driven by an IRX: the handler runs
//! in interrupt context with the module's GP, a nonzero result arms it again
//! and zero ends it, after ps2sdk's open threadman (iop/system/threadman).
use ps2::{
    Memory,
    iop_bios::{ALARM_RETURN, INTERRUPT_STACK, ModuleState},
    iop_hle::IopHle,
};
const GP: u32 = 0x800;
const HANDLER: u32 = 0x300;
const CLOCK: u32 = 0x700;
const AGAIN: u32 = 0x708;
const LOG: u32 = 0x900;
const COUNT: u32 = 0x920;
const PHASE: u32 = 0x924;
const RET1: u32 = 0x928;
const RET2: u32 = 0x92c;
const RET3: u32 = 0x930;
const RET4: u32 = 0x934;
const DELAY: u32 = 0x514;
const SET_ALARM: u32 = 0x51c;
const CANCEL_ALARM: u32 = 0x524;
/// USec2SysClock(100) at the IOP's 36.864 MHz.
const MIN_WAIT: u32 = 3686;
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
fn irx() -> Vec<u8> {
    let alarm = |call| [ptr(4, CLOCK), ptr(5, HANDLER), ptr(6, LOG), jal(call), 0];
    let mut code = vec![mov(23, 31)];
    code.extend(alarm(SET_ALARM));
    code.push(save(2, RET1));
    code.extend(alarm(SET_ALARM));
    code.push(save(2, RET2));
    // The same handler with another argument was never set.
    code.extend([
        ptr(4, HANDLER),
        imm(9, 0, 5, 0),
        jal(CANCEL_ALARM),
        0,
        save(2, RET3),
    ]);
    code.extend([imm(9, 0, 8, 1), save(8, PHASE)]);
    // 1 ms: room for the first call and two more at 5000 clocks each.
    code.extend([imm(9, 0, 4, 1000), jal(DELAY), 0]);
    code.extend([
        ptr(4, HANDLER),
        ptr(5, LOG),
        jal(CANCEL_ALARM),
        0,
        save(2, RET4),
    ]);
    code.extend([
        imm(9, 0, 8, 2),
        save(8, PHASE),
        imm(9, 0, 2, 0),
        23 << 21 | 8,
        0,
    ]);
    assert!(code.len() * 4 < HANDLER as usize);
    let handler = vec![
        imm(0x2b, 4, 4, 0),
        imm(0x2b, 4, 28, 4),
        imm(0x2b, 4, 29, 8),
        imm(0x2b, 4, 31, 12),
        load(8, COUNT),
        0,
        imm(9, 8, 8, 1),
        save(8, COUNT),
        load(2, AGAIN),
        0,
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
    put(&mut b, LOAD + 0x500, 0x41e0_0000);
    half(&mut b, LOAD + 0x508, 0x102);
    b[LOAD + 0x50c..LOAD + 0x514].copy_from_slice(b"thbase\0\0");
    for (i, ordinal) in [33u32, 35, 37].into_iter().enumerate() {
        put(&mut b, LOAD + 0x514 + i * 8, 0x03e0_0008);
        put(&mut b, LOAD + 0x518 + i * 8, 0x2400_0000 | ordinal);
    }
    put(&mut b, LOAD + CLOCK as usize, 10); // Shorter than the minimum wait.
    put(&mut b, LOAD + AGAIN as usize, 5000);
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

struct Machine {
    memory: Memory,
    hle: IopHle,
    module: u32,
    base: u32,
}
impl Machine {
    fn new() -> Self {
        let mut memory = Memory::new();
        let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
        let module = hle.load_module(&mut memory, &irx()).unwrap();
        let base = hle.bios().module_status(module).unwrap().base;
        hle.start_module(&mut memory, module, &[]).unwrap();
        Self {
            memory,
            hle,
            module,
            base,
        }
    }
    fn get(&self, offset: u32) -> u32 {
        self.memory
            .read_u32(0x1c00_0000 | (self.base + offset))
            .unwrap()
    }
    fn set(&mut self, offset: u32, value: u32) {
        self.memory
            .write_u32(0x1c00_0000 | (self.base + offset), value)
            .unwrap();
    }
    /// Steps until COUNT reaches `count`, returning the clocks it took.
    fn until_count(&mut self, count: u32, limit: u32) -> u32 {
        for clocks in 0..limit {
            if self.get(COUNT) == count {
                return clocks;
            }
            self.hle.advance_bios(&mut self.memory, 1).unwrap();
        }
        panic!("alarm call {count} did not come within {limit} clocks");
    }
}

#[test]
fn idle_batches_stop_before_alarm_entry_and_resume_at_the_same_clock() {
    let (mut batch, mut single) = (Machine::new(), Machine::new());
    assert_eq!(batch.hle.idle_ticks(&batch.memory), 0);
    for m in [&mut batch, &mut single] {
        m.hle.advance_bios(&mut m.memory, 128).unwrap();
        assert_eq!(m.get(PHASE), 1);
    }
    let idle = batch.hle.idle_ticks(&batch.memory);
    assert!(idle > 3000);
    let bios = batch.hle.bios();
    assert_eq!(bios.kernel().now() + idle + 1, bios.next_alarm().unwrap());
    for ticks in [idle, 1, 1, 17, 4900, 40_000] {
        batch.hle.advance_bios(&mut batch.memory, ticks).unwrap();
        for _ in 0..ticks {
            single.hle.advance_bios(&mut single.memory, 1).unwrap();
        }
        assert_eq!(batch.hle.snapshot(), single.hle.snapshot());
        assert_eq!(
            batch.hle.bios().next_alarm(),
            single.hle.bios().next_alarm()
        );
        assert_eq!(
            batch.hle.bios().kernel().now(),
            single.hle.bios().kernel().now()
        );
        assert_eq!(
            batch.memory.read(0x1c00_0000, 0x20_0000).unwrap(),
            single.memory.read(0x1c00_0000, 0x20_0000).unwrap()
        );
        if ticks == idle {
            assert!(!batch.hle.bios().in_interrupt());
            assert_eq!(batch.hle.idle_ticks(&batch.memory), 0);
        } else if ticks == 1 {
            assert!(batch.hle.bios().in_interrupt());
            assert_eq!(batch.hle.idle_ticks(&batch.memory), 0);
        }
    }
    assert_eq!(batch.get(PHASE), 2);
}

#[test]
fn an_alarm_runs_its_handler_in_interrupt_context_again_while_it_asks_and_then_ends() {
    let mut m = Machine::new();
    let start = m.until_count(0, 1) + {
        let mut clocks = 0;
        while m.get(PHASE) != 1 {
            m.hle.advance_bios(&mut m.memory, 1).unwrap();
            clocks += 1;
            assert!(clocks < 2000, "the IRX did not set its alarm");
        }
        clocks
    };
    assert_eq!(m.get(RET1), 0);
    assert_eq!(
        m.get(RET2) as i32,
        -104,
        "the same handler and argument twice"
    );
    assert_eq!(m.get(RET3) as i32, -105, "cancelling an alarm never set");
    assert_eq!(
        m.get(CLOCK),
        MIN_WAIT,
        "a short clock is raised in the caller's structure"
    );
    assert_eq!(m.get(COUNT), 0);

    // The first call comes after the minimum wait, not after 10 clocks: counted
    // from the module's start, with the instructions before SetAlarm and
    // before the handler's count.
    let first = m.until_count(1, 10_000);
    assert!(
        (MIN_WAIT..MIN_WAIT + 64).contains(&(first + start)),
        "{first} + {start}"
    );
    assert_eq!(m.get(LOG), m.base + LOG, "a0 is the argument");
    assert_eq!(
        m.get(LOG + 4),
        m.base + GP,
        "the GP of the code that set it"
    );
    assert!(INTERRUPT_STACK.contains(&m.get(LOG + 8)));
    assert_eq!(m.get(LOG + 12), ALARM_RETURN);

    // Its result, 5000, is the time to the next call.
    let second = m.until_count(2, 10_000);
    assert!((4990..=5010).contains(&second), "{second}");
    // Let the second call read its result and return before changing it.
    for _ in 0..20 {
        m.hle.advance_bios(&mut m.memory, 1).unwrap();
    }
    m.set(AGAIN, 0);
    m.until_count(3, 10_000);
    // Zero ended it: the IRX's own CancelAlarm finds nothing.
    for _ in 0..60_000 {
        m.hle.advance_bios(&mut m.memory, 1).unwrap();
        if m.get(PHASE) == 2 {
            break;
        }
    }
    assert_eq!(m.get(PHASE), 2);
    assert_eq!(m.get(COUNT), 3);
    assert_eq!(m.get(RET4) as i32, -105);
    for _ in 0..200 {
        m.hle.advance_bios(&mut m.memory, 1).unwrap();
    }
    assert_eq!(
        m.hle.bios().module_status(m.module).unwrap().state,
        ModuleState::Returned(0)
    );
}
