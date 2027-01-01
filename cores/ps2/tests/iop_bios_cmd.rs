//! Actual o32 SendCmdIntr imports, physical DMA9 IRQ and guest semaphore wake.
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::{BOOT_END, COMMAND_BUFFER, COMMAND_INITIALIZED, IopHle, SIF_INITIALIZED},
    sif_rpc::{self as wire, CommandHeader},
};
const GP: u32 = 0x800;
const CALLBACK: u32 = 0x400;
const PACKET: u32 = 0x900;
const EXTRA: u32 = 0xa00;
const LOG: u32 = 0x1100;
const SEMA: u32 = 0x1140;
const EE_CMD: u32 = 0x40000;
const EE_SOURCE: u32 = 0x50000;
const EE_DATA: u32 = 0x300000;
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
fn ptr(rt: u32, p: u32) -> u32 {
    imm(9, 28, rt, p as i32 - GP as i32)
}
fn load(rt: u32, p: u32) -> u32 {
    imm(0x23, 28, rt, p as i32 - GP as i32)
}
fn save(rt: u32, p: u32) -> u32 {
    imm(0x2b, 28, rt, p as i32 - GP as i32)
}
fn jal(p: u32) -> u32 {
    0x0c000000 | (p >> 2)
}
fn image(extra: bool, ordinal: u32) -> Vec<u8> {
    let entry = if ordinal == 28 {
        let mut entry = vec![
            mov(23, 31),
            imm(9, 29, 29, -32),
            ptr(4, 0xe00),
            jal(0x694),
            0,
            save(2, SEMA),
            imm(15, 0, 4, 0x8000),
            imm(13, 4, 4, 0x19),
            ptr(5, PACKET),
            imm(9, 0, 6, 16),
            if extra { ptr(7, EXTRA) } else { mov(7, 0) },
        ];
        entry.extend([
            imm(15, 0, 8, if extra { 0x30 } else { 0 }),
            imm(0x2b, 29, 8, 16),
            imm(9, 0, 8, if extra { 1024 } else { 0 }),
            imm(0x2b, 29, 8, 20),
            ptr(8, CALLBACK),
            imm(0x2b, 29, 8, 24),
            load(8, SEMA),
            0,
            imm(0x2b, 29, 8, 28),
            jal(0x614),
            0,
            save(2, LOG),
            load(4, SEMA),
            0,
            jal(0x69c),
            0,
            save(2, LOG + 4),
            imm(9, 29, 29, 32),
            imm(9, 0, 8, 0x66),
            imm(9, 0, 2, 0),
            23 << 21 | 8,
            save(8, LOG + 8),
        ]);
        entry
    } else {
        // sceSifSendCmd and isceSifSendCmd take six arguments, no callback, and leave no semaphore to wait on.
        vec![
            mov(23, 31),
            imm(9, 29, 29, -32),
            imm(15, 0, 4, 0x8000),
            imm(13, 4, 4, 0x19),
            ptr(5, PACKET),
            imm(9, 0, 6, 16),
            if extra { ptr(7, EXTRA) } else { mov(7, 0) },
            imm(15, 0, 8, if extra { 0x30 } else { 0 }),
            imm(0x2b, 29, 8, 16),
            imm(9, 0, 8, if extra { 1024 } else { 0 }),
            imm(0x2b, 29, 8, 20),
            jal(0x614),
            0,
            save(2, LOG),
            imm(9, 29, 29, 32),
            imm(9, 0, 8, 0x66),
            imm(9, 0, 2, 0),
            23 << 21 | 8,
            save(8, LOG + 8),
        ]
    };
    let callback = vec![
        save(4, LOG + 0x20),
        save(28, LOG + 0x24),
        0x40086000,
        0, // MFC0 has the real R3000A load delay before the status store.
        save(8, LOG + 0x28),
        load(8, LOG + 0x30),
        0,
        imm(9, 8, 8, 1),
        save(8, LOG + 0x30),
        save(31, LOG + 0x34),
        jal(0x6a4),
        0,
        save(2, LOG + 0x38),
        load(31, LOG + 0x34),
        imm(9, 0, 8, 0x77),
        0x03e00008,
        save(8, LOG + 0x3c),
    ];
    let mut rels = Vec::new();
    for (start, code) in [(0, &entry), (CALLBACK, &callback)] {
        for (i, &v) in code.iter().enumerate() {
            if v >> 26 == 3 {
                rels.push((start + i as u32 * 4, 4));
            }
        }
    }
    const LOAD: usize = 0x100;
    const INFO: usize = 0x1100;
    const SH: usize = 0x1140;
    const REL: usize = 0x11c0;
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
        0x70000080,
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
        put(&mut b, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0, GP, 0x800, 0x800, 0x400]
        .into_iter()
        .enumerate()
    {
        put(&mut b, INFO + i * 4, v);
    }
    for (start, code) in [(0, entry), (CALLBACK, callback)] {
        for (i, v) in code.into_iter().enumerate() {
            put(&mut b, LOAD + start as usize + i * 4, v);
        }
    }
    for (at, name, ordinals) in [
        (0x600, *b"sifcmd\0\0", &[ordinal][..]),
        (0x680, *b"thsemap\0", &[4, 8, 7][..]),
    ] {
        put(&mut b, LOAD + at, 0x41e00000);
        half(&mut b, LOAD + at + 8, 0x101);
        b[LOAD + at + 12..LOAD + at + 20].copy_from_slice(&name);
        for (i, &n) in ordinals.iter().enumerate() {
            put(&mut b, LOAD + at + 20 + i * 8, 0x03e00008);
            put(&mut b, LOAD + at + 24 + i * 8, 0x24000000 | n);
        }
    }
    put(&mut b, LOAD + PACKET as usize + 12, 0x87654321);
    for i in 0..1024 {
        b[LOAD + EXTRA as usize + i] = i as u8;
    }
    put(&mut b, LOAD + 0xe0c, 1);
    put(&mut b, SH + 44, 9);
    put(&mut b, SH + 56, REL as u32);
    put(&mut b, SH + 60, rels.len() as u32 * 8);
    put(&mut b, SH + 76, 8);
    for (i, (at, kind)) in rels.into_iter().enumerate() {
        put(&mut b, REL + i * 8, at);
        put(&mut b, REL + i * 8 + 4, kind);
    }
    b
}
fn packet(command: u32, size: usize, opt: u32) -> Vec<u8> {
    let mut b = vec![0; size];
    CommandHeader {
        packet_size: size as u8,
        data_size: 0,
        destination: 0,
        command,
        option: opt,
    }
    .encode_into(&mut b)
    .unwrap();
    b
}
struct Machine {
    m: Memory,
    h: IopHle,
    module: u32,
    base: u32,
}
impl Machine {
    fn new(extra: bool) -> Self {
        Self::with_send(extra, 28)
    }
    fn with_send(extra: bool, ordinal: u32) -> Self {
        let mut m = Memory::new();
        let h = IopHle::boot_console(&mut m, Default::default()).unwrap();
        m.write_u32(0x1000e000, 1).unwrap();
        let mut s = Self {
            m,
            h,
            module: 0,
            base: 0,
        };
        s.arm();
        let mut init = packet(wire::CMD_INIT, 20, 0);
        put(&mut init, 16, EE_CMD);
        s.command(&init);
        for _ in 0..8 {
            s.transport();
        }
        assert_eq!(s.m.read_u32(EE_CMD + 8).unwrap(), wire::CMD_SET_SREG);
        s.m.write_u32(EE_CMD, 0).unwrap();
        s.arm();
        s.command(&packet(wire::CMD_INIT, 16, 1));
        for _ in 0..3 {
            s.transport();
        }
        s.m.write_u32(0x1000c000, 0).unwrap();
        s.module = s.h.load_module(&mut s.m, &image(extra, ordinal)).unwrap();
        s.base = s.h.bios().module_status(s.module).unwrap().base;
        s.h.start_module(&mut s.m, s.module, &[]).unwrap();
        s
    }
    fn get(&self, p: u32) -> u32 {
        self.m.read_u32(0x1c000000 | (self.base + p)).unwrap()
    }
    fn guest(&mut self) {
        self.h.advance_bios(&mut self.m, 1).unwrap();
    }
    fn transport(&mut self) {
        self.m.advance(1);
        assert_eq!(self.m.device_error, None);
        self.h.pump(&mut self.m, 16).unwrap();
    }
    fn tick(&mut self) {
        self.transport();
        self.guest();
    }
    fn arm(&mut self) {
        self.m.write_u32(0x1000e010, 1 << 5).unwrap();
        self.m.write_u32(0x1000c000, 0x184).unwrap();
    }
    fn command(&mut self, bytes: &[u8]) {
        let q = bytes.len().div_ceil(16);
        let mut b = vec![0; 16 + q * 16];
        put(&mut b, 0, COMMAND_BUFFER | 0xc0000000);
        put(&mut b, 4, q as u32 * 4);
        b[16..16 + bytes.len()].copy_from_slice(bytes);
        self.m.load(EE_SOURCE, &b).unwrap();
        for (a, v) in [
            (0x1000c410, EE_SOURCE),
            (0x1000c420, q as u32 + 1),
            (0x1000c400, 0x100),
        ] {
            self.m.write_u32(a, v).unwrap();
        }
    }
    fn queued_without_device_time(&mut self) {
        for _ in 0..128 {
            self.guest();
            if self.get(LOG) != 0 {
                break;
            }
        }
        assert_ne!(self.get(LOG), 0);
        self.h.pump(&mut self.m, 16).unwrap();
        assert_eq!(self.get(LOG + 0x30), 0);
        assert_eq!(
            self.m.iop_hardware.dma.read(0x1f801574).unwrap() & (1 << 26),
            0
        );
    }
    fn finish(&mut self) {
        for _ in 0..512 {
            self.tick();
            if self.h.bios().module_status(self.module).unwrap().state == ModuleState::Returned(0) {
                break;
            }
        }
        assert_eq!(
            self.h.bios().module_status(self.module).unwrap().state,
            ModuleState::Returned(0)
        );
        assert_eq!(self.get(LOG + 8), 0x66);
        assert_eq!(self.get(LOG + 0x30), 1);
        assert_eq!(self.get(LOG + 0x20), self.get(SEMA));
        assert_eq!(self.get(LOG + 0x24), self.base + GP);
        assert_eq!(self.get(LOG + 0x28) & 0x3f, 4); // Real IRQ: IEc=0, IEp=1.
        assert_eq!(self.get(LOG + 0x38), 0);
        assert_eq!(self.get(LOG + 0x3c), 0x77);
        assert_eq!(self.get(LOG + 4), 0);
        assert_eq!(self.h.bios().sif_dma().snapshot().callbacks_completed, 1);
        let sema = self
            .h
            .bios()
            .kernel()
            .semaphore_status(self.get(SEMA))
            .unwrap();
        assert_eq!((sema.current, sema.waiters), (0, 0));
    }
}
#[test]
fn padman_command_callback_runs_only_after_source_irq_even_before_ee_accepts_packet() {
    let mut s = Machine::new(false);
    s.queued_without_device_time();
    assert_eq!(s.m.read_u32(EE_CMD).unwrap(), 0);
    for _ in 0..256 {
        s.tick();
        if s.get(LOG + 0x3c) == 0x77 {
            break;
        }
    }
    assert_eq!(s.get(LOG + 0x3c), 0x77);
    assert!(s.h.bios().in_interrupt());
    assert_eq!(s.get(LOG + 8), 0);
    s.finish();
    assert_eq!(s.m.read_u32(EE_CMD).unwrap(), 0);
    s.arm();
    for _ in 0..8 {
        s.transport();
    }
    let h = CommandHeader::decode(s.m.read(EE_CMD, 16).unwrap()).unwrap();
    assert_eq!(
        (h.command, h.packet_size, h.data_size, h.option),
        (0x80000019, 16, 0, 0x87654321)
    );
}
#[test]
fn full_fifo_keeps_callback_and_waiter_pending_and_extra_payload_is_live() {
    let mut s = Machine::new(true);
    s.m.load(EE_DATA, &vec![0xcc; 1024]).unwrap();
    s.queued_without_device_time();
    for _ in 0..128 {
        s.tick();
    }
    assert_eq!(s.m.sif.fifo[0].free(), 0);
    assert_eq!(s.get(LOG + 0x30), 0);
    assert_eq!(s.get(LOG + 8), 0);
    let sema = s.h.bios().kernel().semaphore_status(s.get(SEMA)).unwrap();
    assert_eq!((sema.current, sema.waiters), (0, 1));
    let p = s.m.iop_hardware.dma.channels[9].madr;
    let offset = (p - s.base - EXTRA) as usize;
    assert!(offset > 128 && offset < 1024);
    let mut expected: Vec<u8> = (0..1024).map(|i| i as u8).collect();
    expected[offset..offset + 4].copy_from_slice(&0xabcdef12u32.to_le_bytes());
    s.m.write_u32(0x1c000000 | p, 0xabcdef12).unwrap();
    s.arm();
    s.finish();
    for _ in 0..8 {
        s.transport();
    }
    assert_eq!(s.m.read(EE_DATA, 1024).unwrap(), expected);
    let h = CommandHeader::decode(s.m.read(EE_CMD, 16).unwrap()).unwrap();
    assert_eq!(
        (h.command, h.data_size, h.destination, h.option),
        (0x80000019, 1024, EE_DATA, 0x87654321)
    );
}
#[test]
fn reboot_cancels_blocked_command_without_firing_its_guest_semaphore_callback() {
    let mut s = Machine::new(true);
    s.queued_without_device_time();
    for _ in 0..128 {
        s.tick();
    }
    assert_eq!(s.get(LOG + 0x30), 0);
    let heap = s.h.bios().sysmem();
    s.command(&packet(wire::CMD_RESET, 104, 0));
    for _ in 0..512 {
        if !heap.is_active() {
            break;
        }
        assert_eq!(s.get(LOG + 0x30), 0);
        s.tick();
    }
    assert!(!heap.is_active());
    let b = s.h.bios().sif_dma().snapshot();
    assert_eq!((b.callbacks_completed, b.callbacks_cancelled), (0, 1));
    assert_eq!(s.m.read_u32(EE_CMD).unwrap(), 0);
    s.m.write_u32(0x1000f230, SIF_INITIALIZED | COMMAND_INITIALIZED | BOOT_END)
        .unwrap();
    for _ in 0..64 {
        s.tick();
        if s.h.snapshot().reboots_completed == 1 {
            break;
        }
    }
    assert_eq!(s.h.snapshot().reboots_completed, 1);
    assert_eq!(s.h.bios().sif_dma().snapshot().callbacks_completed, 0);
}

/// sceSifSendCmd (12) and isceSifSendCmd (13): the same packet and extra payload reach the EE as
/// with SendCmdIntr, with no callback to wait for, and the call returns a transfer id.
#[test]
fn plain_send_cmd_imports_deliver_the_packet_and_its_extra_payload() {
    for ordinal in [12, 13] {
        let mut s = Machine::with_send(true, ordinal);
        s.m.load(EE_DATA, &vec![0xcc; 1024]).unwrap();
        for _ in 0..512 {
            s.tick();
            if s.h.bios().module_status(s.module).unwrap().state == ModuleState::Returned(0) {
                break;
            }
        }
        assert_eq!(
            s.h.bios().module_status(s.module).unwrap().state,
            ModuleState::Returned(0)
        );
        assert_eq!(s.get(LOG + 8), 0x66);
        assert_ne!(
            s.get(LOG),
            0,
            "a transfer id, not a refusal (ordinal {ordinal})"
        );
        s.arm();
        for _ in 0..16 {
            s.transport();
        }
        let h = CommandHeader::decode(s.m.read(EE_CMD, 16).unwrap()).unwrap();
        assert_eq!(
            (
                h.command,
                h.packet_size,
                h.data_size,
                h.destination,
                h.option
            ),
            (0x80000019, 16, 1024, EE_DATA, 0x87654321),
            "ordinal {ordinal}"
        );
        let expected: Vec<u8> = (0..1024).map(|i| i as u8).collect();
        assert_eq!(s.m.read(EE_DATA, 1024).unwrap(), expected);
        assert_eq!(s.h.bios().sif_dma().snapshot().callbacks_completed, 0);
    }
}
