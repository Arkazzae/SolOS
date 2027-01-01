use psp::io::{FileInfo, FileSystem, NOT_FOUND};
use psp::kernel::{CALLBACK_RETURN, Kernel, MPEG_CALLBACK_RETURN, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, Psp};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
#[path = "common/module_image.rs"]
mod module_image;
#[path = "common/mod.rs"]
mod mpeg_common;
use module_image::{half, image, word};
const ENTRY: u32 = 0x08804000;
const RETURN: u32 = ENTRY + 0x30;
const STUB: u32 = ENTRY + 0x800;
const CALLBACK: u32 = ENTRY + 0x1000;
const WORKER: u32 = ENTRY + 0x1400;
const USER_CB: u32 = ENTRY + 0x1600;
const TRACE: u32 = ENTRY + 0x1a00;
const PATH: u32 = TRACE + 0x200;
const NAME: u32 = TRACE + 0x300;
const RING: u32 = 0x08a00000;
const HANDLE: u32 = RING + 0x100;
const WORK: u32 = RING + 0x10000;
const DATA: u32 = RING + 0x20000;
const SOURCE: u32 = RING + 0x40000;
const GROUPS: &[(&str, &[u32])] = &[
    (
        "sceMpeg",
        &[
            0x682a619b, 0x37295ed8, 0xd8c5f121, 0xb240a59e, 0x606a4649, 0x874624d6, 0xb5f6dc87,
            0x42560f23, 0x167afd9e, 0xe1ce83a7, 0x800c44df,
        ],
    ),
    (
        "ThreadManForUser",
        &[
            0x446d8de6, 0xf475845d, 0xceadeb47, 0xe81caf8f, 0xc11ba8c4, 0x349d6d6c, 0x616403ba,
            0x383f7bcc,
        ],
    ),
    ("IoFileMgrForUser", &[0x109f50bc, 0xa0b5a7c2, 0xe23eec33]),
    ("sceAudio", &[0xa2beaa6c, 0x5ec81c55, 0x136caf51]),
];
fn stub(lib: &str, nid: u32) -> u32 {
    let mut index = 0;
    for &(name, nids) in GROUPS {
        for &id in nids {
            if name == lib && id == nid {
                return STUB + index * 8;
            }
            index += 1;
        }
    }
    panic!("missing test import {lib} {nid:x}")
}
fn jal(address: u32) -> u32 {
    0x0c000000 | (address >> 2 & 0x03ffffff)
}
fn li(reg: u32, value: u32) -> [u32; 2] {
    [
        0x3c000000 | (reg << 16) | (value >> 16),
        0x34000000 | (reg << 21) | (reg << 16) | (value & 0xffff),
    ]
}
fn words(m: &mut Memory, address: u32, code: &[u32]) {
    m.load(
        address,
        &code
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>(),
    )
    .unwrap();
}
fn machine() -> Psp {
    let mut b = image(ENTRY, false, "mpeg", None, 0xd632acdb);
    b.resize(0x2000, 0);
    word(&mut b, 68, 0x1800);
    word(&mut b, 72, 0x20000);
    word(&mut b, 0x16c, ENTRY + 0x500);
    word(&mut b, 0x170, ENTRY + 0x500 + 20 * GROUPS.len() as u32);
    let (mut index, mut name_offset) = (0, 0x800);
    for (i, &(name, nids)) in GROUPS.iter().enumerate() {
        let at = 0x600 + i * 20;
        word(&mut b, at, ENTRY + name_offset as u32 - 0x100);
        b[at + 8] = 5;
        half(&mut b, at + 10, nids.len() as u16);
        word(&mut b, at + 12, ENTRY + 0x600 + index * 4);
        word(&mut b, at + 16, STUB + index * 8);
        let bytes = format!("{name}\0");
        b[name_offset..name_offset + bytes.len()].copy_from_slice(bytes.as_bytes());
        name_offset += bytes.len();
        for &nid in nids {
            word(&mut b, 0x700 + index as usize * 4, nid);
            index += 1;
        }
    }
    let mut p = Psp::boot_elf(&b).unwrap();
    p.memory_mut().load(NAME, b"MPEG worker\0").unwrap();
    p
}
fn begin(p: &mut Psp, lib: &str, nid: u32, args: &[u32]) {
    let c = p.cpu_mut();
    c.r[4..12].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    c.r[31] = RETURN;
    c.jump(stub(lib, nid));
}
fn until(p: &mut Psp, address: u32) {
    for _ in 0..30000 {
        if p.cpu().pc == address {
            return;
        }
        p.step().unwrap();
    }
    panic!("guest did not reach {address:x}, PC{:x}", p.cpu().pc);
}
fn call(p: &mut Psp, lib: &str, nid: u32, args: &[u32]) -> u32 {
    begin(p, lib, nid, args);
    until(p, RETURN);
    p.cpu().r[2]
}
fn setup_mpeg(p: &mut Psp, argument: u32, capacity: u32) {
    assert_eq!(call(p, "sceMpeg", 0x682a619b, &[]), 0);
    assert_eq!(
        call(
            p,
            "sceMpeg",
            0x37295ed8,
            &[RING, capacity, DATA, capacity * 0x868, CALLBACK, argument]
        ),
        0
    );
    assert_eq!(
        call(
            p,
            "sceMpeg",
            0xd8c5f121,
            &[HANDLE, WORK, 0x10000, RING, 512, 0, 0]
        ),
        0
    );
}
fn packet() -> Vec<u8> {
    mpeg_common::padded(
        mpeg_common::pes(0xe0, b"real packet bytes", Some(90000), None),
        2048,
    )
}
#[derive(Debug)]
struct Files {
    bytes: Vec<u8>,
    reads: Arc<AtomicUsize>,
}
impl FileSystem for Files {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        if path == "disc0:/movie.pmf" {
            Ok(FileInfo {
                size: self.bytes.len() as u64,
                is_directory: false,
            })
        } else {
            Err(NOT_FOUND)
        }
    }
    fn read(&mut self, path: &str, offset: u64, output: &mut [u8]) -> Result<usize, u32> {
        self.stat(path)?;
        self.reads.fetch_add(1, Ordering::SeqCst);
        let at = (offset as usize).min(self.bytes.len());
        let n = output.len().min(self.bytes.len() - at);
        output[..n].copy_from_slice(&self.bytes[at..at + n]);
        Ok(n)
    }
}
fn async_callback(p: &mut Psp) {
    let mut code = vec![];
    code.extend(li(8, TRACE));
    code.extend([
        0xad1c0000,
        0xad040004,
        0xad050008,
        0xad06000c,
        0xad1d0010,
        0xad1f0014,
        0x27bdffe0,
        0xafbf001c,
        0xafb00018,
        0xafa4000c,
        0xafa50008,
        0xafa60010,
        0x8cc40000,
        0x8fa5000c,
        0x8fa60008,
        0x000632c0,
        jal(stub("IoFileMgrForUser", 0xa0b5a7c2)),
        0,
        0x8fa80010,
        0x8d040000,
    ]);
    code.extend(li(5, TRACE + 0x40));
    code.extend([jal(stub("IoFileMgrForUser", 0xe23eec33)), 0]);
    code.extend(li(8, TRACE + 0x40));
    code.extend([
        0x8d020000, 0x000212c3, 0x44806000, 0xd0650020, 0x00000011, 0x00000013, 0x8fb00018,
        0x8fbf001c, 0x03e00008, 0x27bd0020,
    ]);
    words(p.memory_mut(), CALLBACK, &code);
}
fn copy_callback(p: &mut Psp) {
    let mut code = vec![];
    code.extend(li(8, TRACE));
    code.extend([0xad1c0000, 0x8d0a0018, 0x254a0001, 0xad0a0018]);
    code.extend([
        0x24090200, 0x8cc80000, 0xac880000, 0x24840004, 0x24c60004, 0x2529ffff, 0x1520fffa, 0,
        0x03e00008, 0x24020001,
    ]);
    words(p.memory_mut(), CALLBACK, &code);
}
fn worker(p: &mut Psp) -> u32 {
    let mut code = li(8, TRACE + 0x100).to_vec();
    code.extend([0x24090001, 0xad090000, 0x03e00008, 0]);
    words(p.memory_mut(), WORKER, &code);
    let id = call(
        p,
        "ThreadManForUser",
        0x446d8de6,
        &[NAME, WORKER, 0x30, 0x1000, 0],
    );
    assert_eq!(call(p, "ThreadManForUser", 0xf475845d, &[id, 0, 0]), 0);
    id
}
#[test]
fn real_guest_async_io_callback_blocks_preempts_and_restores_original_put_context() {
    let mut p = machine();
    let reads = Arc::new(AtomicUsize::new(0));
    p.attach_filesystem(Box::new(Files {
        bytes: packet(),
        reads: reads.clone(),
    }))
    .unwrap();
    p.memory_mut().load(PATH, b"disc0:/movie.pmf\0").unwrap();
    let fd = call(&mut p, "IoFileMgrForUser", 0x109f50bc, &[PATH, 1, 0]);
    assert_eq!(fd, 3);
    p.memory_mut().write_u32(TRACE + 0x80, fd).unwrap();
    p.cpu_mut().r[28] = 0x12345678;
    setup_mpeg(&mut p, TRACE + 0x80, 4);
    async_callback(&mut p);
    let worker = worker(&mut p);
    p.cpu_mut().r[28] = 0x99887766;
    p.cpu_mut().r[16] = 0xfeedbeef;
    p.cpu_mut().hi = 0x12345678;
    p.cpu_mut().lo = 0x9abcdef0;
    p.cpu_mut().fpu.r[12] = 0xdeadbeef;
    p.cpu_mut().vfpu.registers[32] = 0xcafe0011;
    begin(&mut p, "sceMpeg", 0xb240a59e, &[RING, 1, 4]);
    let mut expected = p.cpu().clone();
    expected.jump(RETURN);
    expected.r[2] = 1;
    until(&mut p, CALLBACK);
    assert_eq!(&p.cpu().r[4..7], &[DATA, 1, TRACE + 0x80]);
    assert_eq!(p.cpu().r[28], 0x12345678);
    assert_eq!(p.cpu().r[31], MPEG_CALLBACK_RETURN);
    assert_eq!(p.kernel().unwrap().mpeg.stats().packets_committed, 0);
    assert!(
        p.kernel()
            .unwrap()
            .calls()
            .iter()
            .all(|c| c.nid != 0xb240a59e)
    );
    until(&mut p, RETURN);
    assert_eq!(p.cpu().r, expected.r);
    assert_eq!(p.cpu().fpu, expected.fpu);
    assert_eq!(p.cpu().vfpu, expected.vfpu);
    assert_eq!(
        (p.cpu().hi, p.cpu().lo, p.cpu().pc, p.cpu().next_pc),
        (expected.hi, expected.lo, expected.pc, expected.next_pc)
    );
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    assert_eq!(p.memory().read_copy(DATA, 2048).unwrap(), packet());
    assert_eq!(p.memory().read_u32(TRACE + 0x100).unwrap(), 1);
    assert!(p.kernel().unwrap().clock_us >= 4000);
    assert_eq!(
        p.kernel()
            .unwrap()
            .threads()
            .find(|t| t.id == worker)
            .unwrap()
            .state,
        ThreadState::Exited
    );
    assert_eq!(p.kernel().unwrap().mpeg.stats().packets_committed, 1);
    assert_eq!(
        p.kernel()
            .unwrap()
            .calls()
            .iter()
            .filter(|c| c.nid == 0xb240a59e && c.result == 1)
            .count(),
        1
    );
}
#[test]
fn short_guest_returns_repeat_the_producer_without_recapturing_the_put_caller() {
    let mut p = machine();
    p.memory_mut().load(SOURCE, &packet()).unwrap();
    p.cpu_mut().r[28] = 0x12345678;
    setup_mpeg(&mut p, SOURCE, 4);
    copy_callback(&mut p);
    p.cpu_mut().r[28] = 0x44556677;
    p.cpu_mut().r[17] = 0x0badf00d;
    assert_eq!(call(&mut p, "sceMpeg", 0xb240a59e, &[RING, 3, 4]), 3);
    assert_eq!(p.cpu().r[17], 0x0badf00d);
    assert_eq!(p.cpu().r[28], 0x44556677);
    assert_eq!(p.memory().read_u32(TRACE).unwrap(), 0x12345678);
    assert_eq!(p.memory().read_u32(TRACE + 24).unwrap(), 3);
    for i in 0..3 {
        assert_eq!(
            p.memory().read_copy(DATA + i * 2048, 2048).unwrap(),
            packet()
        );
    }
    assert_eq!(p.kernel().unwrap().mpeg.stats().callbacks_requested, 3);
    assert_eq!(p.kernel().unwrap().mpeg.stats().packets_committed, 3);
    assert_eq!(
        p.kernel()
            .unwrap()
            .calls()
            .iter()
            .filter(|c| c.nid == 0xb240a59e)
            .count(),
        1
    );
}

#[test]
fn threadman_callback_can_nest_inside_the_ordinary_producer_and_nested_put_keeps_its_owner() {
    let mut p = machine();
    p.memory_mut().load(SOURCE, &packet()).unwrap();
    p.cpu_mut().r[28] = 0x12345678;
    setup_mpeg(&mut p, SOURCE, 4);
    copy_callback(&mut p);
    let copy = p.memory().read_copy(CALLBACK, 128).unwrap();
    p.memory_mut().load(CALLBACK + 0x200, &copy).unwrap();
    let mut user = li(8, TRACE + 0x180).to_vec();
    user.extend([
        0xad1c0000, 0xad040004, 0xad050008, 0xad06000c, 0x03e00008, 0x24020000,
    ]);
    words(p.memory_mut(), USER_CB, &user);
    let id = call(&mut p, "ThreadManForUser", 0xe81caf8f, &[NAME, USER_CB, 77]);
    assert_eq!(call(&mut p, "ThreadManForUser", 0xc11ba8c4, &[id, 88]), 0);
    let mut cb = vec![
        0x27bdffe0,
        0xafbf001c,
        0xafa40000,
        0xafa50004,
        0xafa60008,
        jal(stub("ThreadManForUser", 0x349d6d6c)),
        0,
    ];
    cb.extend(li(4, RING));
    cb.extend([0x24050001, 0x24060004, jal(stub("sceMpeg", 0xb240a59e)), 0]);
    cb.extend(li(8, TRACE + 0x20));
    cb.extend([
        0xad020000,
        0x8fa40000,
        0x8fa50004,
        0x8fa60008,
        0x8fbf001c,
        0x08000000 | ((CALLBACK + 0x200) >> 2 & 0x3ffffff),
        0x27bd0020,
    ]);
    words(p.memory_mut(), CALLBACK, &cb);
    begin(&mut p, "sceMpeg", 0xb240a59e, &[RING, 1, 4]);
    until(&mut p, USER_CB);
    assert_eq!(p.cpu().r[31], CALLBACK_RETURN);
    assert_eq!(&p.cpu().r[4..7], &[1, 88, 77]);
    // A jump cannot prematurely retire the outer HLE while its nested frame is
    // still active. A normal callback return then completes the original flow.
    let user_context = p.cpu().clone();
    p.cpu_mut().jump(MPEG_CALLBACK_RETURN);
    assert!(p.step().is_err());
    assert_eq!(p.kernel().unwrap().mpeg.stats().packets_committed, 0);
    *p.cpu_mut() = user_context;
    until(&mut p, RETURN);
    assert_eq!(p.cpu().r[2], 1);
    assert_eq!(p.memory().read_u32(TRACE + 0x20).unwrap(), 0x80618005);
    assert_eq!(p.memory().read_u32(TRACE).unwrap(), 0x12345678);
    assert_eq!(p.memory().read_u32(TRACE + 0x180).unwrap(), ENTRY + 0x150);
    assert_eq!(p.memory().read_u32(TRACE + 0x184).unwrap(), 1);
    assert_eq!(p.kernel().unwrap().mpeg.stats().callbacks_requested, 1);
    assert_eq!(p.kernel().unwrap().mpeg.stats().packets_committed, 1);
    assert_eq!(
        p.kernel()
            .unwrap()
            .calls()
            .iter()
            .filter(|c| c.nid == 0xb240a59e && c.result == 1)
            .count(),
        1
    );
}

fn kernel_setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    memory.load(NAME, b"MPEG lifecycle\0").unwrap();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x20000,
            flags: 7,
        }],
        ENTRY + 0x150,
    )
    .unwrap();
    (kernel, cpu, memory)
}
fn kcall(
    k: &mut Kernel,
    c: &mut Cpu,
    m: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> u32 {
    c.r[4..12].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    k.invoke(
        &Import {
            library: library.into(),
            nid,
            stub: STUB,
        },
        c,
        m,
    )
    .unwrap();
    c.r[2]
}
fn k_mpeg(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) {
    assert_eq!(kcall(k, c, m, "sceMpeg", 0x682a619b, &[]), 0);
    assert_eq!(
        kcall(
            k,
            c,
            m,
            "sceMpeg",
            0x37295ed8,
            &[RING, 4, DATA, 4 * 0x868, CALLBACK, SOURCE]
        ),
        0
    );
    assert_eq!(
        kcall(
            k,
            c,
            m,
            "sceMpeg",
            0xd8c5f121,
            &[HANDLE, WORK, 0x10000, RING, 512, 0, 0]
        ),
        0
    );
}
fn launch_worker(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    let id = kcall(
        k,
        c,
        m,
        "ThreadManForUser",
        0x446d8de6,
        &[NAME, WORKER, 0x10, 0x1000, 0],
    );
    assert_eq!(
        kcall(k, c, m, "ThreadManForUser", 0xf475845d, &[id, 0, 0]),
        0
    );
    assert_eq!(k.current_thread(), id);
    kcall(k, c, m, "sceMpeg", 0xb240a59e, &[RING, 1, 4]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(k.mpeg.stats().pending_callbacks, 1);
    id
}
#[test]
fn thread_exit_and_external_terminate_cancel_the_continuation_before_uid_restart() {
    for terminate in [false, true] {
        let (mut k, mut c, mut m) = kernel_setup();
        k_mpeg(&mut k, &mut c, &mut m);
        let owner = launch_worker(&mut k, &mut c, &mut m);
        if terminate {
            kcall(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0xceadeb47,
                &[1000],
            );
            assert_eq!(k.current_thread(), 1);
            assert_eq!(
                kcall(
                    &mut k,
                    &mut c,
                    &mut m,
                    "ThreadManForUser",
                    0x616403ba,
                    &[owner]
                ),
                0
            );
        } else {
            c.r[2] = 7;
            k.handle_return(&mut c, &mut m).unwrap();
        }
        assert_eq!(k.current_thread(), 1);
        assert_eq!(k.mpeg.stats().pending_callbacks, 0);
        assert_eq!(k.mpeg.stats().packets_committed, 0);
        assert_eq!(
            k.threads().find(|t| t.id == owner).unwrap().state,
            ThreadState::Exited
        );
        assert_eq!(
            kcall(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0xf475845d,
                &[owner, 0, 0]
            ),
            0
        );
        assert_eq!(k.current_thread(), owner);
        kcall(&mut k, &mut c, &mut m, "sceMpeg", 0xb240a59e, &[RING, 1, 4]);
        assert_eq!(c.pc, CALLBACK);
        assert_eq!(k.mpeg.stats().pending_callbacks, 1);
        c.r[2] = u32::MAX;
        c.jump(MPEG_CALLBACK_RETURN);
        k.handle_mpeg_callback_return(&mut c, &mut m).unwrap();
        assert_eq!(c.pc, WORKER);
        assert_eq!(c.r[2], u32::MAX);
        assert_eq!(k.mpeg.stats().pending_callbacks, 0);
    }
}
#[test]
fn another_thread_can_delete_and_recreate_the_context_without_inheriting_an_old_callback() {
    let (mut k, mut c, mut m) = kernel_setup();
    k_mpeg(&mut k, &mut c, &mut m);
    let owner = launch_worker(&mut k, &mut c, &mut m);
    kcall(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xceadeb47,
        &[1000],
    );
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        kcall(&mut k, &mut c, &mut m, "sceMpeg", 0x606a4649, &[HANDLE]),
        0
    );
    assert_eq!(
        kcall(
            &mut k,
            &mut c,
            &mut m,
            "sceMpeg",
            0xd8c5f121,
            &[HANDLE, WORK, 0x10000, RING, 512, 0, 0]
        ),
        0
    );
    k.advance_cycles(1000 * 222);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), owner);
    assert_eq!(
        kcall(&mut k, &mut c, &mut m, "sceMpeg", 0xb240a59e, &[RING, 1, 4]),
        0x80618005
    );
    assert_eq!(k.mpeg.stats().pending_callbacks, 0);
    c.r[2] = 1;
    c.jump(MPEG_CALLBACK_RETURN);
    k.handle_mpeg_callback_return(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, WORKER);
    assert_eq!(c.r[2], 0x80618009);
    assert_eq!(k.mpeg.stats().packets_committed, 0);
    assert_eq!(m.read_u32(RING + 8).unwrap(), 0);
    assert!(k.handle_mpeg_callback_return(&mut c, &mut m).is_err());
    kcall(&mut k, &mut c, &mut m, "sceMpeg", 0xb240a59e, &[RING, 1, 4]);
    assert_eq!(c.pc, CALLBACK);
    assert_eq!(k.mpeg.stats().pending_callbacks, 1);
}

#[test]
fn interrupt_and_suspended_dispatch_reject_producer_entry_before_any_mpeg_mutation() {
    let (mut k, mut c, mut m) = kernel_setup();
    k_mpeg(&mut k, &mut c, &mut m);
    assert_eq!(
        kcall(&mut k, &mut c, &mut m, "ThreadManForUser", 0x3ad58b8c, &[]),
        1
    );
    let stats = k.mpeg.stats();
    assert_eq!(
        kcall(&mut k, &mut c, &mut m, "sceMpeg", 0xb240a59e, &[RING, 1, 4]),
        0x800201a7
    );
    assert_eq!(k.mpeg.stats(), stats);
    kcall(&mut k, &mut c, &mut m, "ThreadManForUser", 0x27e22ec2, &[1]);
    assert_eq!(
        kcall(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xca04a2b9,
            &[30, 0, USER_CB, 0]
        ),
        0
    );
    assert_eq!(
        kcall(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xfb8e22ec,
            &[30, 0]
        ),
        0
    );
    let deadline = psp::devices::Devices::next_vblank(k.clock_us);
    k.advance_cycles(((deadline - k.clock_us) * 222) as u32);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, USER_CB);
    let generation = m.write_generation();
    for (nid, args) in [
        (0xb240a59e, vec![RING, 1, 4]),
        (0x800c44df, vec![HANDLE, 0, 0, 1]),
        (0x0e3c2e9d, vec![HANDLE, 0, 512, 0, 0]),
    ] {
        assert_eq!(
            kcall(&mut k, &mut c, &mut m, "sceMpeg", nid, &args),
            0x80020064
        );
        assert_eq!(k.mpeg.stats(), stats);
        assert_eq!(m.write_generation(), generation);
    }
}
#[test]
fn malformed_producer_data_stops_at_return_without_replaying_guest_io_or_claiming_success() {
    let mut p = machine();
    p.memory_mut().load(SOURCE, &[0xa5; 2048]).unwrap();
    setup_mpeg(&mut p, SOURCE, 4);
    copy_callback(&mut p);
    begin(&mut p, "sceMpeg", 0xb240a59e, &[RING, 1, 4]);
    until(&mut p, MPEG_CALLBACK_RETURN);
    let stats = p.kernel().unwrap().mpeg.stats();
    let instructions = p.instructions();
    let first = p.step().unwrap_err().to_string();
    assert!(first.contains("MPEG"));
    assert_eq!(p.cpu().pc, MPEG_CALLBACK_RETURN);
    assert_eq!(p.step().unwrap_err().to_string(), first);
    assert_eq!(p.instructions(), instructions);
    assert_eq!(p.kernel().unwrap().mpeg.stats(), stats);
    assert_eq!(stats.packets_committed, 0);
    assert_eq!(p.memory().read_u32(TRACE + 24).unwrap(), 1);
    assert!(
        p.kernel()
            .unwrap()
            .calls()
            .iter()
            .all(|call| call.nid != 0xb240a59e)
    );
}
#[test]
fn guest_negative_callback_result_is_returned_signed_without_committing_packets() {
    let mut p = machine();
    setup_mpeg(&mut p, SOURCE, 4);
    let mut code = li(2, 0x80010013).to_vec();
    code.extend([0x03e00008, 0]);
    words(p.memory_mut(), CALLBACK, &code);
    assert_eq!(
        call(&mut p, "sceMpeg", 0xb240a59e, &[RING, 2, 4]),
        0x80010013
    );
    assert_eq!(p.kernel().unwrap().mpeg.stats().packets_committed, 0);
    assert_eq!(p.kernel().unwrap().mpeg.stats().pending_callbacks, 0);
    assert_eq!(
        p.kernel().unwrap().calls().back().unwrap().result,
        0x80010013
    );
}

#[derive(Debug)]
struct AuthoredFactory;
#[derive(Debug)]
struct AuthoredDecoder {
    pending: bool,
    draining: bool,
}
impl psp::mpeg::decoder::DecoderFactory for AuthoredFactory {
    fn capabilities(&self) -> psp::mpeg::decoder::CodecCapabilities {
        psp::mpeg::decoder::CodecCapabilities {
            h264: false,
            atrac3: false,
            atrac3_plus: true,
        }
    }
    fn open(
        &mut self,
        c: psp::mpeg::decoder::DecoderConfig,
    ) -> Result<Box<dyn psp::mpeg::decoder::Decoder>, psp::mpeg::decoder::DecoderError> {
        assert_eq!(c.codec, psp::mpeg::decoder::Codec::Atrac3Plus);
        assert_eq!(
            (c.channels, c.sample_rate, c.block_align),
            (Some(2), Some(44100), Some(376))
        );
        Ok(Box::new(AuthoredDecoder {
            pending: false,
            draining: false,
        }))
    }
}
impl psp::mpeg::decoder::Decoder for AuthoredDecoder {
    fn submit(
        &mut self,
        au: psp::mpeg::decoder::EncodedAu<'_>,
    ) -> Result<psp::mpeg::decoder::SubmitStatus, psp::mpeg::decoder::DecoderError> {
        assert_eq!(au.bytes.len(), 376);
        self.pending = true;
        Ok(psp::mpeg::decoder::SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<psp::mpeg::decoder::Receive, psp::mpeg::decoder::DecoderError> {
        use psp::mpeg::decoder::{AudioFrame, Receive};
        if self.pending {
            self.pending = false;
            Ok(Receive::Audio(AudioFrame {
                samples: [1234, -2345].repeat(2048),
                channels: 2,
                sample_rate: 44100,
                pts: Some(90000),
            }))
        } else {
            Ok(if self.draining {
                Receive::Drained
            } else {
                Receive::NeedInput
            })
        }
    }
    fn begin_drain(&mut self) -> Result<(), psp::mpeg::decoder::DecoderError> {
        self.draining = true;
        Ok(())
    }
    fn reset(&mut self) -> Result<(), psp::mpeg::decoder::DecoderError> {
        self.pending = false;
        self.draining = false;
        Ok(())
    }
}
#[test]
fn guest_mpeg_imports_write_authored_backend_pcm_then_sceaudio_reaches_the_host_drain() {
    let mut p = machine();
    p.attach_mpeg_decoder(Box::new(AuthoredFactory)).unwrap();
    let mut payload = vec![0, 0, 0, 0, 0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0];
    payload.resize(388, 0);
    let bytes = mpeg_common::padded(mpeg_common::pes(0xbd, &payload, Some(90000), None), 2048);
    p.memory_mut().load(SOURCE, &bytes).unwrap();
    setup_mpeg(&mut p, SOURCE, 4);
    copy_callback(&mut p);
    assert_eq!(call(&mut p, "sceMpeg", 0xb240a59e, &[RING, 1, 4]), 1);
    let stream = call(&mut p, "sceMpeg", 0x42560f23, &[HANDLE, 1, 0]);
    let (es, au, pcm, attr) = (0x08b00000, 0x08b01000, 0x08b02000, 0x08b01100);
    assert_eq!(call(&mut p, "sceMpeg", 0x167afd9e, &[HANDLE, es, au]), 0);
    p.memory_mut().write_u32(attr, 0x13579bdf).unwrap();
    assert_eq!(
        call(&mut p, "sceMpeg", 0xe1ce83a7, &[HANDLE, stream, au, attr]),
        0
    );
    assert_eq!(p.memory().read_u32(attr).unwrap(), 0x13579bdf);
    assert_eq!(
        call(&mut p, "sceMpeg", 0x800c44df, &[HANDLE, au, pcm, 1]),
        0
    );
    assert_eq!(
        p.memory().read_copy(pcm, 8192).unwrap(),
        [1234i16.to_le_bytes(), (-2345i16).to_le_bytes()]
            .concat()
            .repeat(2048)
    );
    assert_eq!(call(&mut p, "sceAudio", 0xa2beaa6c, &[44100]), 0);
    assert_eq!(call(&mut p, "sceAudio", 0x5ec81c55, &[0, 2048, 0]), 0);
    p.drain_audio(10000);
    assert_eq!(
        call(&mut p, "sceAudio", 0x136caf51, &[0, 0x8000, pcm]),
        2048
    );
    assert_eq!(call(&mut p, "ThreadManForUser", 0xceadeb47, &[50000]), 0);
    let frames = p.drain_audio(10000);
    let played: Vec<_> = frames.into_iter().filter(|s| *s != [0, 0]).collect();
    assert_eq!(
        played,
        vec![[1234, -2345]; (2048usize * 48000).div_ceil(44100)]
    );
    assert_eq!(p.kernel().unwrap().mpeg.stats().audio_frames_written, 1);
    assert_eq!(p.kernel().unwrap().audio.stats().submitted_frames, 2048);
}
