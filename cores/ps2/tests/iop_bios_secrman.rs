//! Original hand-assembled IRX fixtures: real native import thunks and normal
//! R3000A MC callbacks. PIO IRQ17 stays masked; the registered driver itself
//! owns every SIO2 access. SECRMAN has no host-side serial shortcut here.
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::{HleError, IopHle},
    iop_kernel::{ThreadState, WaitReason},
    iop_secrman::{PACKET_BYTES, RX_OFFSET, TX_OFFSET},
};
const LOAD: usize = 0x100;
const FILE_BYTES: usize = 0x2400;
const MEMORY_BYTES: usize = 0x2600;
const GP: u32 = 0x2100;
const CALLBACK: u32 = 0x800;
const DEVICE_ID: u32 = 0xf00;
const SEM_PARAMS: u32 = 0x2200;
const SECR: u32 = 0x1814;
const SEMA: u32 = 0x1894;
const OUT: u32 = 0x5000;
const PARAMS: u32 = 0x5800;
const SENTINEL: u32 = 0xfeed_cafe;
const STAGE: u32 = OUT + 0x60;
const ENTERED: u32 = OUT + 0x64;
fn imm(op: u32, rs: u32, rt: u32, n: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(n)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn put32(b: &mut [u8], at: usize, n: u32) {
    b[at..at + 4].copy_from_slice(&n.to_le_bytes());
}
fn put16(b: &mut [u8], at: usize, n: u16) {
    b[at..at + 2].copy_from_slice(&n.to_le_bytes());
}
fn get(m: &Memory, a: u32) -> u32 {
    m.read_u32(0x1c000000 | a).unwrap()
}
fn write(m: &mut Memory, a: u32, b: &[u8]) {
    m.load(0x1c000000 | a, b).unwrap();
}
#[derive(Default)]
struct Code {
    origin: u32,
    words: Vec<u32>,
}
impl Code {
    fn at(origin: u32) -> Self {
        Self {
            origin,
            words: Vec::new(),
        }
    }
    fn emit(&mut self, w: u32) {
        self.words.push(w);
    }
    fn extend(&mut self, words: &[u32]) {
        self.words.extend_from_slice(words);
    }
    fn call(&mut self, target: u32, delay: u32) {
        let pc = self.origin + self.words.len() as u32 * 4;
        let displacement = (target as i32 - pc as i32 - 4) / 4;
        self.extend(&[0x04110000 | u32::from(displacement as i16 as u16), delay]);
    }
    fn marker(&mut self, address: u32, value: u16) {
        self.extend(&[imm(9, 0, 8, value), imm(0x2b, 0, 8, address as u16)]);
    }
}
#[derive(Clone, Copy)]
enum Mode {
    NoHandler,
    Serial,
    BlockingSerial,
    ConnectedReply,
    Wake,
}
fn fixture(mode: Mode, port: u16, slot: u16, cnum: u16) -> Vec<u8> {
    let mut entry = Code::at(0);
    entry.extend(&[mov(16, 31), 0x04110001, 0, imm(9, 31, 17, (-12i16) as u16)]); // s1=image base.
    if matches!(mode, Mode::Wake) {
        entry.extend(&[imm(0x23, 0, 4, PARAMS as u16), 0]);
        entry.call(SEMA + 8, 0);
        entry.emit(imm(0x2b, 0, 2, (OUT + 0x50) as u16));
    } else {
        if matches!(mode, Mode::BlockingSerial) {
            entry.emit(imm(9, 17, 4, SEM_PARAMS as u16));
            entry.call(SEMA, 0);
            entry.emit(imm(0x2b, 0, 2, PARAMS as u16));
        }
        if !matches!(mode, Mode::NoHandler) {
            entry.emit(imm(9, 17, 4, CALLBACK as u16));
            entry.call(SECR, imm(9, 0, 2, 0x55));
            entry.emit(imm(0x2b, 0, 2, OUT as u16));
            entry.emit(imm(9, 17, 4, DEVICE_ID as u16));
            entry.call(SECR + 8, imm(9, 0, 2, 0x66));
            entry.emit(imm(0x2b, 0, 2, (OUT + 4) as u16));
        }
        entry.emit(imm(0x2b, 0, 29, (OUT + 0x2c) as u16));
        entry.marker(STAGE, 1);
        entry.extend(&[imm(9, 0, 4, port), imm(9, 0, 5, slot), imm(9, 0, 6, cnum)]);
        entry.call(SECR + 16, imm(9, 0, 2, 0x77));
        entry.extend(&[
            imm(0x2b, 0, 2, (OUT + 8) as u16),
            imm(0x2b, 0, 28, (OUT + 12) as u16),
            imm(0x2b, 0, 29, (OUT + 0x30) as u16),
        ]);
        entry.marker(STAGE, 2);
    }
    entry.extend(&[16 << 21 | 8, imm(9, 0, 2, 0)]); // Actual module return: resident0.
    let mut callback = Code::at(CALLBACK);
    callback.extend(&[
        mov(18, 31),
        mov(19, 6),
        imm(0x23, 0, 8, (OUT + 16) as u16),
        0,
        imm(9, 8, 8, 1),
        imm(0x2b, 0, 8, (OUT + 16) as u16),
        imm(0x2b, 0, 4, (OUT + 20) as u16),
        imm(0x2b, 0, 5, (OUT + 24) as u16),
        imm(0x2b, 0, 6, (OUT + 28) as u16),
        imm(0x2b, 0, 28, (OUT + 32) as u16),
        imm(0x2b, 0, 29, (OUT + 36) as u16),
    ]);
    callback.marker(ENTERED, 1);
    if matches!(mode, Mode::BlockingSerial) {
        callback.extend(&[imm(0x23, 0, 4, PARAMS as u16), 0]);
        callback.call(SEMA + 16, 0);
        callback.emit(imm(0x2b, 0, 2, (OUT + 0x54) as u16));
    }
    if matches!(mode, Mode::ConnectedReply) {
        callback.extend(&[
            imm(0x2b, 19, 0, 0),
            imm(0x23, 19, 9, 120),
            0,
            imm(9, 0, 10, 0x2b),
            imm(0x28, 9, 10, 3),
            imm(9, 0, 10, 0x5a),
            imm(0x28, 9, 10, 4),
        ]);
    } else {
        // t0=physical SIO2 base. Load SEND3 and 5-byte TX/RX addresses from the
        // actual packet, not from test-provided fake transport return values.
        callback.extend(&[
            imm(15, 0, 8, 0xbf80),
            imm(13, 8, 8, 0x8200),
            imm(0x23, 19, 9, 40),
            0,
            imm(0x2b, 8, 9, 0),
            imm(0x2b, 8, 0, 4),
        ]);
        // port control arrays are indexed by the actual a0 port saved in OUT+20.
        callback.extend(&[
            imm(0x23, 0, 12, (OUT + 20) as u16),
            0,
            12 << 16 | 13 << 11 | 3 << 6,
            8 << 21 | 13 << 16 | 13 << 11 | 0x21,
            12 << 16 | 12 << 11 | 2 << 6,
            19 << 21 | 12 << 16 | 12 << 11 | 0x21,
            imm(0x23, 12, 9, 4),
            0,
            imm(0x2b, 13, 9, 0x40),
            imm(0x23, 12, 9, 20),
            0,
            imm(0x2b, 13, 9, 0x44),
            imm(0x23, 19, 10, 116),
            imm(0x23, 19, 11, 120),
            0,
        ]);
        for i in 0..5 {
            callback.extend(&[imm(0x24, 10, 12, i), 0, imm(0x28, 8, 12, 0x60)]);
        }
        callback.extend(&[imm(9, 0, 9, 1), imm(0x2b, 8, 9, 0x68)]);
        let retry = callback.words.len();
        callback.extend(&[imm(0x23, 8, 9, 0x80), 0]);
        let branch = callback.words.len();
        callback.extend(&[
            imm(4, 9, 0, (retry as i16 - branch as i16 - 1) as u16),
            0,
            imm(0x23, 8, 9, 0x6c),
            0,
            imm(0x2b, 19, 9, 0),
        ]);
        for i in 0..5 {
            callback.extend(&[imm(0x24, 8, 9, 0x64), 0, imm(0x28, 11, 9, i)]);
        }
        callback.extend(&[imm(0x23, 19, 9, 0), 0, imm(0x2b, 0, 9, (OUT + 0x38) as u16)]);
        for i in 0..5 {
            callback.extend(&[
                imm(0x24, 11, 9, i),
                0,
                imm(0x28, 0, 9, (OUT + 0x3c + i as u32) as u16),
            ]);
        }
    }
    callback.extend(&[18 << 21 | 8, imm(9, 0, 2, 1)]);
    let info = LOAD + FILE_BYTES;
    let mut b = vec![0; info + 24];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    put16(&mut b, 16, 0xff80);
    put16(&mut b, 18, 8);
    put32(&mut b, 20, 1);
    put32(&mut b, 28, 52);
    put16(&mut b, 40, 52);
    put16(&mut b, 42, 32);
    put16(&mut b, 44, 2);
    for (i, n) in [
        0x70000080,
        info as u32,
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
        FILE_BYTES as u32,
        MEMORY_BYTES as u32,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put32(&mut b, 52 + i * 4, n);
    }
    for (i, n) in [u32::MAX, 0, GP, 0x2000, 0x400, 0x200]
        .into_iter()
        .enumerate()
    {
        put32(&mut b, info + i * 4, n);
    }
    assert!(entry.words.len() * 4 < 0x800);
    assert!(callback.words.len() * 4 < 0x700);
    for code in [entry, callback] {
        for (i, w) in code.words.into_iter().enumerate() {
            put32(&mut b, LOAD + code.origin as usize + i * 4, w);
        }
    }
    // A registered device-ID callback must not be invoked by AuthCard6, which
    // already receives cnum explicitly. Its real guest marker detects misuse.
    for (i, w) in [
        imm(9, 0, 8, 1),
        imm(0x2b, 0, 8, (OUT + 0x58) as u16),
        0x03e00008,
        imm(9, 0, 2, 17),
    ]
    .into_iter()
    .enumerate()
    {
        put32(&mut b, LOAD + DEVICE_ID as usize + i * 4, w);
    }
    for (table, name, version, ordinals) in [
        (0x1800, *b"secrman\0", 0x103, &[4u16, 5, 6][..]),
        (0x1880, *b"thsemap\0", 0x101, &[4u16, 6, 8][..]),
    ] {
        put32(&mut b, LOAD + table, 0x41e00000);
        put16(&mut b, LOAD + table + 8, version);
        b[LOAD + table + 12..LOAD + table + 20].copy_from_slice(&name);
        for (i, &ordinal) in ordinals.iter().enumerate() {
            put32(&mut b, LOAD + table + 20 + i * 8, 0x03e00008);
            put32(
                &mut b,
                LOAD + table + 24 + i * 8,
                0x24000000 | u32::from(ordinal),
            );
        }
    }
    for (i, n) in [0, 0, 0, 1].into_iter().enumerate() {
        put32(&mut b, LOAD + SEM_PARAMS as usize + i * 4, n);
    }
    b
}
struct Run {
    m: Memory,
    h: IopHle,
    ticks: u64,
}
impl Run {
    fn new() -> Self {
        let mut m = Memory::new();
        let h = IopHle::boot(&mut m).unwrap();
        write(&mut m, OUT, &SENTINEL.to_le_bytes().repeat(32));
        for a in [OUT + 16, OUT + 0x58, STAGE, ENTERED] {
            write(&mut m, a, &0u32.to_le_bytes());
        }
        Self { m, h, ticks: 0 }
    }
    fn start(&mut self, mode: Mode, port: u16, slot: u16, cnum: u16) -> (u32, u32) {
        let id = self
            .h
            .load_module(&mut self.m, &fixture(mode, port, slot, cnum))
            .unwrap();
        let base = self.h.bios().module_status(id).unwrap().base;
        self.h
            .start_module(&mut self.m, id, &[b"secr-fixture"])
            .unwrap();
        (id, base)
    }
    fn step(&mut self) -> Result<(), HleError> {
        self.m.advance(8);
        assert_eq!(self.m.device_error, None);
        self.ticks += 1;
        self.h.advance_bios(&mut self.m, 1)
    }
    fn until(&mut self, address: u32, value: u32) {
        for _ in 0..2000 {
            if get(&self.m, address) == value {
                return;
            }
            self.step().unwrap();
        }
        panic!("marker {address:x} did not reach {value:x}");
    }
    fn finish(&mut self, id: u32) {
        for _ in 0..3000 {
            if matches!(
                self.h.bios().module_status(id).unwrap().state,
                ModuleState::Returned(_)
            ) {
                return;
            }
            self.step().unwrap();
        }
        panic!("module {id} did not return");
    }
}

#[test]
fn no_handler_returns_primary_zero_without_packet_heap_serial_or_implicit_clock_work() {
    let mut r = Run::new();
    let (id, _) = r.start(Mode::NoHandler, u16::MAX, (-77i16) as u16, u16::MAX);
    r.until(STAGE, 1);
    let heap = r.h.bios().sysmem().snapshot();
    let sio = r.m.iop_hardware.sio2.snapshot();
    let now = r.h.bios().kernel().now();
    let steps = r.ticks;
    r.until(STAGE, 2);
    assert_eq!(get(&r.m, OUT + 8), 0);
    assert_eq!(r.h.bios().sysmem().snapshot(), heap);
    assert_eq!(r.m.iop_hardware.sio2.snapshot(), sio);
    assert_eq!(
        r.h.bios().kernel().now() - now,
        r.ticks - steps,
        "only actual requested IOP ticks elapsed"
    );
    assert_eq!(get(&r.m, OUT + 16), 0);
    r.finish(id);
    assert_eq!(r.h.bios().module_return(id), Some(0));
}

#[test]
fn registered_guest_mc_transport_sees_real_packet_drives_sio2_and_auth_fails_only_after_return() {
    for (port, slot) in [(2, 0), (3, 7)] {
        let mut r = Run::new();
        let (id, base) = r.start(Mode::Serial, port, slot, 19);
        r.until(ENTERED, 1);
        let p = get(&r.m, OUT + 28);
        let heap = r.h.bios().sysmem();
        assert_eq!((get(&r.m, OUT), get(&r.m, OUT + 4)), (0x55, 0x66));
        assert_eq!(
            (get(&r.m, OUT + 20), get(&r.m, OUT + 24)),
            (u32::from(port), u32::from(slot))
        );
        assert_eq!(get(&r.m, OUT + 32), base + GP);
        assert_eq!(get(&r.m, OUT + 8), SENTINEL);
        let status = r.h.bios().module_status(id).unwrap();
        let ModuleState::Starting(thread) = status.state else {
            panic!("auth returned before callback");
        };
        let stack = r.h.bios().kernel().thread_status(thread).unwrap().config;
        assert!(
            (stack.stack_base..stack.stack_base + stack.stack_size).contains(&get(&r.m, OUT + 36))
        );
        assert_eq!(get(&r.m, OUT + 36) & 7, 0);
        assert!(heap.snapshot().allocations.iter().any(|b| b.address == p));
        let packet = r.m.read(0x1c000000 | p, PACKET_BYTES as usize).unwrap();
        assert_eq!(packet.len(), 148);
        assert_eq!(get(&r.m, p), 0);
        assert_eq!(get(&r.m, p + 4 + u32::from(port) * 4), 0xff060505);
        assert_eq!(get(&r.m, p + 20 + u32::from(port) * 4), 0x3ffff);
        assert_eq!(get(&r.m, p + 40), 0x140540 | u32::from(port));
        assert_eq!((get(&r.m, p + 108), get(&r.m, p + 112)), (5, 5));
        assert_eq!(
            (get(&r.m, p + 116), get(&r.m, p + 120)),
            (p + TX_OFFSET, p + RX_OFFSET)
        );
        assert!(packet[124..148].iter().all(|&b| b == 0));
        assert_eq!(
            r.m.read(0x1c000000 | (p + TX_OFFSET), 5).unwrap(),
            [0x81, 0xf3, 0, 0, 0]
        );
        assert_eq!(
            r.m.read(0x1c000000 | (p + RX_OFFSET), 5).unwrap(),
            [0xa5; 5]
        );
        assert_eq!(r.m.iop_hardware.sio2.snapshot().wire_bytes, 0);
        assert_eq!(r.m.iop_hardware.interrupt_mask & (1 << 17), 0);
        r.until(STAGE, 2);
        assert_eq!(get(&r.m, OUT + 8), 0);
        assert_eq!(get(&r.m, OUT + 12), base + GP);
        assert_eq!(get(&r.m, OUT + 0x30), get(&r.m, OUT + 0x2c));
        assert_eq!(get(&r.m, OUT + 16), 1);
        assert_eq!(
            get(&r.m, OUT + 0x58),
            0,
            "device-ID callback is not part of AuthCard6"
        );
        assert_eq!(r.m.read(0x1c000000 | (OUT + 0x3c), 5).unwrap(), [0xff; 5]);
        assert_ne!(get(&r.m, OUT + 0x38) & 0xe000, 0);
        assert_eq!(r.m.iop_hardware.sio2.snapshot().wire_bytes, 5);
        assert!(!heap.snapshot().allocations.iter().any(|b| b.address == p));
        r.finish(id);
        assert_eq!(
            heap.snapshot().allocations.len(),
            1,
            "only resident module image remains"
        );
    }
}

#[test]
fn normal_mc_callback_can_block_and_real_signal_from_another_irx_resumes_it_once() {
    let mut r = Run::new();
    let (id, _) = r.start(Mode::BlockingSerial, 2, 3, 4);
    r.until(ENTERED, 1);
    let p = get(&r.m, OUT + 28);
    let sema = get(&r.m, PARAMS);
    let ModuleState::Starting(thread) = r.h.bios().module_status(id).unwrap().state else {
        panic!()
    };
    for _ in 0..100 {
        if matches!(r.h.bios().kernel().thread_status(thread).unwrap().state,ThreadState::Waiting(WaitReason::Semaphore(s))if s==sema)
        {
            break;
        }
        r.step().unwrap();
    }
    assert!(
        matches!(r.h.bios().kernel().thread_status(thread).unwrap().state,ThreadState::Waiting(WaitReason::Semaphore(s))if s==sema)
    );
    let before = r.h.bios().sysmem().snapshot();
    for _ in 0..50 {
        r.step().unwrap();
    }
    assert_eq!(r.h.bios().sysmem().snapshot(), before);
    assert_eq!(get(&r.m, OUT + 16), 1);
    assert_eq!(get(&r.m, OUT + 8), SENTINEL);
    assert_eq!(r.m.iop_hardware.sio2.snapshot().wire_bytes, 0);
    let (waker, _) = r.start(Mode::Wake, 0, 0, 0);
    r.finish(waker);
    r.until(STAGE, 2);
    assert_eq!(get(&r.m, OUT + 0x50), 0);
    assert_eq!(get(&r.m, OUT + 0x54), 0);
    assert_eq!(get(&r.m, OUT + 16), 1, "wake did not re-enter the callback");
    assert_eq!(get(&r.m, OUT + 8), 0);
    assert_eq!(r.m.iop_hardware.sio2.snapshot().wire_bytes, 5);
    assert!(
        !r.h.bios()
            .sysmem()
            .snapshot()
            .allocations
            .iter()
            .any(|b| b.address == p)
    );
    r.finish(id);
    assert_eq!(r.h.bios().sysmem().snapshot().allocations.len(), 2);
}

#[test]
fn callback_framed_connected_reply_now_completes_as_authentication_success() {
    let mut r = Run::new();
    let (id, _) = r.start(Mode::ConnectedReply, 3, 2, 0x77);
    r.until(ENTERED, 1);
    let p = get(&r.m, OUT + 28);
    r.until(STAGE, 2);
    assert_eq!(
        get(&r.m, OUT + 8),
        1,
        "a callback framing 0x2b+terminator over a clean status authenticates"
    );
    r.finish(id);
    assert_eq!(r.h.bios().module_return(id), Some(0));
    assert_eq!(get(&r.m, OUT + 16), 1);
    assert!(
        !r.h.bios()
            .sysmem()
            .snapshot()
            .allocations
            .iter()
            .any(|b| b.address == p)
    );
    assert_eq!(r.m.iop_hardware.sio2.snapshot().wire_bytes, 0);
}

#[test]
fn a_card_answering_the_serial_exchange_authenticates_through_real_sio2_io() {
    let mut r = Run::new();
    r.m.iop_hardware.sio2.connect_card(0);
    let (id, _) = r.start(Mode::Serial, 2, 0, 19);
    r.until(STAGE, 2);
    let p = get(&r.m, OUT + 28);
    assert_eq!(get(&r.m, OUT + 8), 1, "the card's F3 answer authenticates");
    assert_eq!(
        r.m.read(0x1c000000 | (p + RX_OFFSET), 5).unwrap(),
        [0x00, 0x00, 0x00, 0x2b, 0x55]
    );
    assert_eq!(get(&r.m, p) & 0xe000, 0, "0x6C reports no missing device");
    assert_eq!(r.m.iop_hardware.sio2.snapshot().wire_bytes, 5);
    assert_eq!(
        r.m.iop_hardware.sio2.snapshot().card_auth_commands,
        [1, 0],
        "the F3 went over the wire into the card"
    );
    r.finish(id);
    assert_eq!(r.h.bios().module_return(id), Some(0));
    assert!(
        !r.h.bios()
            .sysmem()
            .snapshot()
            .allocations
            .iter()
            .any(|b| b.address == p)
    );
}
