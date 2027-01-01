//! Registered guest export2 functions execute before physical IOP teardown.
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::{BOOT_END, COMMAND_BUFFER, COMMAND_INITIALIZED, IopHle, SIF_INITIALIZED},
    iop_kernel::{ThreadState, WaitReason},
    sif_rpc::{CMD_RESET, CommandHeader},
};
use std::collections::BTreeMap;
const GP: u32 = 0x380;
const EXPORT: u32 = 0x580;
const OUTPUT: u32 = 0x700;
const EE_SOURCE: u32 = 0x50000;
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
fn save(rt: u32, p: u32) -> u32 {
    imm(0x2b, 28, rt, p as i32 - GP as i32)
}
fn jal(p: u32) -> u32 {
    0x0c000000 | (p >> 2)
}
fn li(rt: u32, n: u32) -> [u32; 2] {
    [imm(15, 0, rt, (n >> 16) as i32), imm(13, rt, rt, n as i32)]
}
fn irx(entry: Vec<u32>, exit: Vec<u32>, name: Option<[u8; 8]>, trace: u32) -> Vec<u8> {
    const LOAD: usize = 0x100;
    const INFO: usize = 0x900;
    const SH: usize = 0x940;
    const REL: usize = 0x9c0;
    let mut rels = Vec::new();
    for (start, code) in [(0x40, &entry), (0x100, &exit)] {
        for (i, &w) in code.iter().enumerate() {
            if w >> 26 == 3 {
                rels.push((start + i as u32 * 4, 4));
            }
        }
    }
    if name.is_some() {
        for at in [EXPORT + 20, EXPORT + 24, EXPORT + 28] {
            rels.push((at, 2));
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
        0x800,
        0x1000,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut b, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0x40, GP, 0x600, 0x200, 0x800]
        .into_iter()
        .enumerate()
    {
        put(&mut b, INFO + i * 4, v);
    }
    assert!(entry.len() * 4 <= 0xc0);
    assert!(exit.len() * 4 < 0x200);
    for (start, code) in [(0x40, entry), (0x100, exit)] {
        for (i, v) in code.into_iter().enumerate() {
            put(&mut b, LOAD + start + i * 4, v);
        }
    }
    put(&mut b, LOAD + 0x300, 0x03e00008);
    for (at, library, ordinals) in [
        (0x400, *b"loadcore", &[6, 7, 27][..]),
        (0x480, *b"thsemap\0", &[4, 8, 6][..]),
        (0x500, *b"thbase\0\0", &[33][..]),
    ] {
        put(&mut b, LOAD + at, 0x41e00000);
        half(
            &mut b,
            LOAD + at + 8,
            if library == *b"loadcore" {
                0x103
            } else {
                0x101
            },
        );
        b[LOAD + at + 12..LOAD + at + 20].copy_from_slice(&library);
        for (i, &n) in ordinals.iter().enumerate() {
            put(&mut b, LOAD + at + 20 + i * 8, 0x03e00008);
            put(&mut b, LOAD + at + 24 + i * 8, 0x24000000 | n);
        }
    }
    if let Some(name) = name {
        put(&mut b, LOAD + EXPORT as usize, 0x41c00000);
        half(&mut b, LOAD + EXPORT as usize + 8, 0x101);
        half(&mut b, LOAD + EXPORT as usize + 10, 1);
        b[LOAD + EXPORT as usize + 12..LOAD + EXPORT as usize + 20].copy_from_slice(&name);
        for (i, v) in [0x40, 0x300, 0x100].into_iter().enumerate() {
            put(&mut b, LOAD + EXPORT as usize + 20 + i * 4, v);
        }
    }
    put(&mut b, LOAD + 0x78c, 1);
    put(&mut b, LOAD + 0x790, trace);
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
fn library(trace: u32, mode: u32, gate: bool, release_self: bool) -> Vec<u8> {
    let mut entry = vec![
        mov(23, 31),
        ptr(4, EXPORT),
        jal(0x414),
        0,
        save(2, OUTPUT),
        ptr(4, EXPORT),
        imm(9, 0, 5, mode as i32),
        jal(0x424),
        0,
        save(2, OUTPUT + 4),
    ];
    if gate {
        entry.extend([ptr(4, 0x780), jal(0x494), 0]);
        entry.extend(li(8, trace));
        entry.push(imm(0x2b, 8, 2, 8));
    }
    entry.extend([imm(9, 0, 2, 0), 23 << 21 | 8, save(2, OUTPUT + 8)]);
    let mut exit = vec![
        imm(9, 29, 29, -32),
        imm(0x2b, 29, 16, 16),
        imm(0x2b, 29, 17, 20),
        imm(0x2b, 29, 31, 24),
    ];
    exit.extend(li(17, trace));
    exit.extend([
        imm(0x23, 17, 8, 0),
        0,
        imm(9, 8, 9, 1),
        imm(0x2b, 17, 9, 0),
        8 << 16 | 8 << 11 | 5 << 6,
        17 << 21 | 8 << 16 | 16 << 11 | 0x21,
        imm(9, 16, 16, 0x100),
        imm(9, 0, 8, mode as i32),
        imm(0x2b, 16, 8, 0),
        imm(0x2b, 16, 4, 4),
        imm(0x2b, 16, 28, 8),
    ]);
    exit.extend(li(10, 0xbf801078));
    exit.extend([
        imm(0x23, 10, 11, 0),
        0,
        imm(0x2b, 10, 11, 0),
        imm(0x2b, 16, 11, 12),
    ]);
    if release_self {
        exit.extend([ptr(4, EXPORT), jal(0x41c), 0, imm(0x2b, 16, 2, 24)]);
    }
    if gate {
        exit.extend([imm(0x23, 17, 4, 8), 0, jal(0x49c), 0, imm(0x2b, 16, 2, 28)]);
    }
    exit.extend([
        mov(13, 16),
        imm(0x23, 29, 31, 24),
        imm(0x23, 29, 17, 20),
        imm(0x23, 29, 16, 16),
        imm(9, 29, 29, 32),
        imm(9, 0, 12, 1),
        0x03e00008,
        imm(0x2b, 13, 12, 20),
    ]);
    let mut name = *b"exitmode";
    name[7] = b'0' + mode as u8;
    irx(entry, exit, Some(name), trace)
}
fn waker(trace: u32) -> Vec<u8> {
    let mut c = vec![mov(23, 31)];
    c.extend(li(16, trace));
    let retry = c.len();
    c.extend([imm(0x23, 16, 8, 4), 0]);
    let branch = c.len();
    c.extend([
        0,
        0,
        imm(0x23, 16, 4, 8),
        0,
        jal(0x4a4),
        0,
        imm(9, 0, 8, 1),
        imm(0x2b, 16, 8, 12),
        imm(9, 0, 2, 0),
        23 << 21 | 8,
        0,
    ]);
    let wait = c.len();
    c[branch] = imm(4, 8, 0, (wait - branch - 1) as i32);
    c.extend([imm(9, 0, 4, 1), jal(0x514), 0]);
    let back = c.len();
    c.extend([imm(4, 0, 0, retry as i32 - back as i32 - 1), 0]);
    irx(c, vec![], None, trace)
}
#[derive(Clone, Debug)]
struct Record {
    mode: u32,
    arg: u32,
    gp: u32,
    control: u32,
    done: u32,
    released: u32,
}
struct Machine {
    m: Memory,
    h: IopHle,
    trace: u32,
}
impl Machine {
    fn new() -> Self {
        let mut m = Memory::new();
        let h = IopHle::boot_console(&mut m, Default::default()).unwrap();
        m.write_u32(0x1000e000, 1).unwrap();
        let trace = h.bios().sysmem().allocate(0x1000).unwrap();
        m.load(0x1c000000 | trace, &[0; 0x1000]).unwrap();
        Self { m, h, trace }
    }
    fn word(&self, p: u32) -> u32 {
        self.m.read_u32(0x1c000000 | p).unwrap()
    }
    fn tick(&mut self) {
        self.m.advance(1);
        assert_eq!(self.m.device_error, None);
        self.h.pump(&mut self.m, 16).unwrap();
        self.h.advance_bios(&mut self.m, 1).unwrap();
    }
    fn start(&mut self, image: &[u8]) -> (u32, u32) {
        let id = self.h.load_module(&mut self.m, image).unwrap();
        let base = self.h.bios().module_status(id).unwrap().base;
        self.h.start_module(&mut self.m, id, &[]).unwrap();
        (id, base)
    }
    fn install(&mut self, mode: u32, gate: bool, release: bool) -> u32 {
        let (id, base) = self.start(&library(self.trace, mode, gate, release));
        for _ in 0..256 {
            self.tick();
            if self.h.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
                break;
            }
        }
        assert_eq!(
            self.h.bios().module_status(id).unwrap().state,
            ModuleState::Returned(0)
        );
        assert_eq!(self.word(base + OUTPUT), 0);
        assert_eq!(self.word(base + OUTPUT + 4), 0);
        let flags = u16::from_le_bytes(
            self.m
                .read(0x1c000000 | (base + EXPORT + 10), 2)
                .unwrap()
                .try_into()
                .unwrap(),
        );
        assert_eq!(u32::from(flags) & 6, mode);
        base
    }
    fn reset(&mut self) {
        let mut p = vec![0; 104];
        CommandHeader {
            packet_size: 104,
            data_size: 0,
            destination: 0,
            command: CMD_RESET,
            option: 0,
        }
        .encode_into(&mut p)
        .unwrap();
        let q = p.len().div_ceil(16);
        let mut b = vec![0; 16 + q * 16];
        put(&mut b, 0, COMMAND_BUFFER | 0xc0000000);
        put(&mut b, 4, q as u32 * 4);
        b[16..16 + p.len()].copy_from_slice(&p);
        self.m.load(EE_SOURCE, &b).unwrap();
        for (a, v) in [
            (0x1000c410, EE_SOURCE),
            (0x1000c420, q as u32 + 1),
            (0x1000c400, 0x100),
        ] {
            self.m.write_u32(a, v).unwrap();
        }
        self.m
            .write_u32(0x1000f230, SIF_INITIALIZED | COMMAND_INITIALIZED | BOOT_END)
            .unwrap();
    }
    fn record(&self, i: u32) -> Record {
        let p = self.trace + 0x100 + i * 32;
        Record {
            mode: self.word(p),
            arg: self.word(p + 4),
            gp: self.word(p + 8),
            control: self.word(p + 12),
            done: self.word(p + 20),
            released: self.word(p + 24),
        }
    }
    fn complete(&mut self, heap: &ps2::iop_heap::SharedSysmem) -> Vec<Record> {
        let mut records = BTreeMap::new();
        // DelayThread has the documented 100us minimum (~3686 IOP ticks),
        // including the waker's one-microsecond request. Allow real time to pass.
        for _ in 0..16384 {
            if heap.is_active() {
                let count = self.word(self.trace);
                assert!(count <= 8);
                for i in 0..count {
                    let r = self.record(i);
                    if r.done == 1 {
                        records.insert(i, r);
                    }
                }
            }
            self.tick();
            if self.h.snapshot().reboots_completed == 1 {
                break;
            }
        }
        assert_eq!(
            self.h.snapshot().reboots_completed,
            1,
            "phase={:?} heap_active={} trace={:?} records={records:?} threads={:?} now={}",
            self.h.snapshot().reboot_phase,
            heap.is_active(),
            if heap.is_active() {
                Some((
                    self.word(self.trace),
                    self.word(self.trace + 4),
                    self.word(self.trace + 8),
                    self.word(self.trace + 12),
                ))
            } else {
                None
            },
            self.h
                .bios()
                .kernel()
                .thread_ids()
                .map(|id| self.h.bios().kernel().thread_status(id).unwrap())
                .collect::<Vec<_>>(),
            self.h.bios().kernel().now()
        );
        assert_eq!(self.h.snapshot().generation, 1);
        assert!(!heap.is_active());
        assert_ne!(self.m.read_u32(0x1000f230).unwrap() & BOOT_END, 0);
        records.into_values().collect()
    }
}
#[test]
fn ei_waits_for_actual_exit_return_then_di_uses_its_selected_libraries_in_order() {
    let mut s = Machine::new();
    let mut bases = BTreeMap::new();
    for mode in [0, 2, 4, 6] {
        let base = s.install(mode, mode == 2, false);
        bases.insert(mode, base);
    }
    assert_ne!(s.word(s.trace + 8), 0);
    s.start(&waker(s.trace));
    let heap = s.h.bios().sysmem();
    s.reset();
    for _ in 0..512 {
        s.tick();
        if s.word(s.trace) == 3 && s.record(2).mode == 2 {
            break;
        }
    }
    assert_eq!(s.word(s.trace), 3);
    assert_eq!(
        (s.record(0).mode, s.record(1).mode, s.record(2).mode),
        (6, 4, 2)
    );
    assert_eq!(s.record(2).done, 0);
    for _ in 0..96 {
        s.tick();
        assert!(heap.is_active());
        assert_eq!(s.h.snapshot().generation, 0);
        assert_eq!(s.word(s.trace), 3);
        assert_eq!(s.record(2).done, 0);
        assert_eq!(s.m.read_u32(0x1000f230).unwrap() & BOOT_END, 0);
    }
    let sema = s.word(s.trace + 8);
    assert!(s.h.bios().kernel().thread_ids().any(|id| {
        s.h.bios()
            .kernel()
            .thread_status(id)
            .is_ok_and(|t| t.state == ThreadState::Waiting(WaitReason::Semaphore(sema)))
    }));
    s.m.write_u32(0x1c000000 | (s.trace + 4), 1).unwrap();
    let records = s.complete(&heap);
    // Independent primary ordering: RegisterLibraryEntries prepends through
    // export.magic/let_next; TerminateResidentLibraries follows library.prev.
    // https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadcore/src/loadcore.c#L732
    // https://github.com/ps2dev/ps2sdk/blob/master/iop/system/modload/src/modload.c#L1962
    assert_eq!(
        records.iter().map(|r| r.mode).collect::<Vec<_>>(),
        [6, 4, 2, 6, 4, 0]
    );
    for (i, r) in records.iter().enumerate() {
        assert_eq!(r.arg, 0);
        assert_eq!(r.gp, bases[&r.mode] + GP);
        assert_eq!(r.control, if i < 3 { 1 } else { 0 });
        assert_eq!(r.done, 1);
    }
}
#[test]
fn guest_exit_may_release_its_own_library_without_losing_the_active_return_token() {
    let mut s = Machine::new();
    let base = s.install(4, false, true);
    let heap = s.h.bios().sysmem();
    s.reset();
    let records = s.complete(&heap);
    assert_eq!(records.len(), 1);
    assert_eq!(
        (
            records[0].mode,
            records[0].arg,
            records[0].gp,
            records[0].released,
            records[0].done
        ),
        (4, 0, base + GP, 0, 1)
    );
    assert!(s.h.bios().module_statuses().next().is_none());
}

#[test]
fn guest_exit_cannot_release_a_library_with_a_real_linked_client() {
    let mut s = Machine::new();
    let base = s.install(4, false, true);
    let code = vec![
        mov(23, 31),
        jal(0x554),
        0,
        imm(9, 0, 2, 0),
        23 << 21 | 8,
        save(2, OUTPUT),
    ];
    let mut client = irx(code, vec![], None, s.trace);
    const LOAD: usize = 0x100;
    put(&mut client, LOAD + 0x540, 0x41e00000);
    half(&mut client, LOAD + 0x548, 0x101);
    client[LOAD + 0x54c..LOAD + 0x554].copy_from_slice(b"exitmod4");
    put(&mut client, LOAD + 0x554, 0x03e00008);
    put(&mut client, LOAD + 0x558, 0x24000001);
    let (id, client_base) = s.start(&client);
    for _ in 0..128 {
        s.tick();
        if s.h.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
            break;
        }
    }
    assert_eq!(
        s.h.bios().module_status(id).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(
        s.word(client_base + 0x554),
        0x08000000 | ((base + 0x300) >> 2)
    );
    let heap = s.h.bios().sysmem();
    s.reset();
    for _ in 0..256 {
        s.tick();
        if s.record(0).done == 1 {
            break;
        }
    }
    assert!(heap.is_active());
    assert_eq!(s.h.snapshot().generation, 0);
    assert_eq!(s.record(0).done, 1);
    // Primary ReleaseLibraryEntries has no teardown exception for clients.
    // https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadcore/src/loadcore.c#L771
    assert_eq!(s.record(0).released as i32, -215);
    assert!(
        s.h.bios()
            .libraries()
            .iter()
            .any(|l| l.name() == *b"exitmod4")
    );
    assert_eq!(
        s.word(client_base + 0x554),
        0x08000000 | ((base + 0x300) >> 2)
    );
    let records = s.complete(&heap);
    assert_eq!(records.len(), 2);
    assert!(
        records
            .iter()
            .all(|r| r.released as i32 == -215 && r.done == 1)
    );
}
