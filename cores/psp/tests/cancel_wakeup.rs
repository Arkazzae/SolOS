//! SDK NID + return/reset semantics independently agree in PPSSPP and Jpcsp.
//! Hardware tests/threads/wakeup validates accumulating/consuming wakeup credits.
use psp::kernel::{Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, Psp, StopReason};
#[path = "common/module_image.rs"]
mod module_image;
const ENTRY: u32 = 0x08804000;
const NAME: u32 = ENTRY + 0x1000;
const CANCEL: u32 = 0xfccfad26;
const WAKE: u32 = 0xd59ead2f;
const SLEEP: u32 = 0x9ace131e;
fn setup() -> (Kernel, Cpu, Memory) {
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    m.load(NAME, b"wakeup credits\0").unwrap();
    let k = Kernel::boot(
        &mut c,
        &mut m,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x2000,
            flags: 7,
        }],
        ENTRY,
    )
    .unwrap();
    (k, c, m)
}
fn library(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, lib: &str, nid: u32, args: &[u32]) -> u32 {
    c.r[4..12].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: lib.into(),
        nid,
        stub: ENTRY + 0x800,
    };
    assert!(Kernel::supports(&import));
    k.invoke(&import, c, m).unwrap();
    k.calls().back().unwrap().result
}
fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    library(k, c, m, "ThreadManForUser", nid, args)
}
fn create(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    let id = call(
        k,
        c,
        m,
        0x446d8de6,
        &[NAME, ENTRY + 0x400, priority, 0x1000, 0, 0],
    );
    assert!(id > 1 && id < 0x80000000);
    id
}
fn count(k: &Kernel, id: u32) -> u32 {
    k.threads().find(|t| t.id == id).unwrap().wakeup_count
}

#[test]
fn returns_the_actual_discarded_count_and_clears_it_once_without_scheduling() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x40);
    call(&mut k, &mut c, &mut m, 0xf475845d, &[id, 0, 0]);
    for _ in 0..3 {
        assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[id]), 0);
    }
    c.jump(ENTRY + 0x80);
    c.r[16] = 0x12345678;
    m.fill(NAME + 0x100, 128, 0xa5).unwrap();
    let clock = k.clock_us;
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 3);
    assert_eq!(count(&k, id), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(k.clock_us, clock);
    assert_eq!(c.pc, ENTRY + 0x80);
    assert_eq!(c.r[16], 0x12345678);
    assert_eq!(m.read_copy(NAME + 0x100, 128).unwrap(), [0xa5; 128]);
}

#[test]
fn zero_uid_aliases_current_and_removing_credits_makes_the_next_sleep_block() {
    let (mut k, mut c, mut m) = setup();
    let worker = create(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, 0xf475845d, &[worker, 0, 0]);
    assert_eq!(k.current_thread(), worker);
    for _ in 0..2 {
        assert_eq!(call(&mut k, &mut c, &mut m, WAKE, &[1]), 0);
    }
    call(&mut k, &mut c, &mut m, 0xceadeb47, &[1000]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[0]), 2);
    assert_eq!(count(&k, 1), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[1]), 0);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(k.current_thread(), worker);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().state,
        ThreadState::Sleeping
    );
}

#[test]
fn a_sleeping_target_remains_asleep_and_a_waiting_semaphore_keeps_its_wait() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10);
    call(&mut k, &mut c, &mut m, 0xf475845d, &[id, 0, 0]);
    call(&mut k, &mut c, &mut m, SLEEP, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0);
    assert_eq!(
        k.threads().find(|t| t.id == id).unwrap().state,
        ThreadState::Sleeping
    );
    call(&mut k, &mut c, &mut m, WAKE, &[id]);
    let sema = call(&mut k, &mut c, &mut m, 0xd6da4ba1, &[NAME, 0, 0, 1, 0]);
    call(&mut k, &mut c, &mut m, 0x4e3a1105, &[sema, 1, 0]);
    assert_eq!(k.current_thread(), 1);
    call(&mut k, &mut c, &mut m, WAKE, &[id]);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 1);
    assert_eq!(
        k.threads().find(|t| t.id == id).unwrap().state,
        ThreadState::WaitingSema { id: sema, count: 1 }
    );
}

#[test]
fn dormant_and_exited_thread_objects_are_valid_but_foreign_and_deleted_uids_are_not() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x10);
    for _ in 0..2 {
        call(&mut k, &mut c, &mut m, WAKE, &[id]);
    }
    let sema = call(&mut k, &mut c, &mut m, 0xd6da4ba1, &[NAME, 0, 0, 1, 0]);
    for invalid in [sema, 0xdeadbeef, u32::MAX] {
        assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[invalid]), 0x80020198);
        assert_eq!(count(&k, id), 2);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 2);
    assert_eq!(
        k.threads().find(|t| t.id == id).unwrap().state,
        ThreadState::Dormant
    );
    call(&mut k, &mut c, &mut m, 0xf475845d, &[id, 0, 0]);
    c.r[2] = 123;
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0);
    call(&mut k, &mut c, &mut m, 0x9fa03cd3, &[id]);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 0x80020198);
}

#[test]
fn cancellation_works_with_dispatch_or_interrupts_disabled_without_enabling_them() {
    let (mut k, mut c, mut m) = setup();
    let id = create(&mut k, &mut c, &mut m, 0x40);
    call(&mut k, &mut c, &mut m, WAKE, &[id]);
    let enabled = call(&mut k, &mut c, &mut m, 0x3ad58b8c, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[id]), 1);
    assert!(!k.dispatch_enabled());
    call(&mut k, &mut c, &mut m, 0x27e22ec2, &[enabled]);
    let enabled = library(&mut k, &mut c, &mut m, "Kernel_Library", 0x092968f4, &[]);
    assert_eq!(call(&mut k, &mut c, &mut m, CANCEL, &[0]), 0);
    assert_eq!(
        library(&mut k, &mut c, &mut m, "Kernel_Library", 0xb55249d2, &[]),
        0
    );
    library(
        &mut k,
        &mut c,
        &mut m,
        "Kernel_Library",
        0x5f10d406,
        &[enabled],
    );
}

#[test]
fn guest_mips_resolves_the_real_nid_and_returns_through_the_import_stub() {
    use module_image::{image, word};
    let mut bytes = image(ENTRY, false, "cancel_wakeup", None, 0xd632acdb);
    word(&mut bytes, 0x16c, ENTRY + 0x100);
    word(&mut bytes, 0x170, ENTRY + 0x114);
    word(&mut bytes, 0x200, ENTRY + 0x140);
    bytes[0x208] = 5;
    bytes[0x20a] = 1;
    word(&mut bytes, 0x20c, ENTRY + 0x160);
    word(&mut bytes, 0x210, ENTRY + 0x180);
    bytes[0x240..0x251].copy_from_slice(b"ThreadManForUser\0");
    word(&mut bytes, 0x260, CANCEL);
    let mut p = Psp::boot_elf(&bytes).unwrap();
    let code = [
        0x24040000,
        0x0c000000 | ((ENTRY + 0x180) >> 2 & 0x03ffffff),
        0,
        0x0000000d,
    ];
    p.memory_mut()
        .load(
            ENTRY + 0x2000,
            &code
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    p.cpu_mut().jump(ENTRY + 0x2000);
    p.cpu_mut().r[2] = 0xdeadbeef;
    assert_eq!(p.run(32).unwrap().reason, StopReason::Break { code: 0 });
    assert_eq!(p.cpu().r[2], 0);
    assert_eq!(p.kernel().unwrap().calls().back().unwrap().nid, CANCEL);
}
