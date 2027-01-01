#[path = "common/module_image.rs"]
mod module_image;
#[path = "../examples/support/session.rs"]
#[allow(dead_code)]
mod session;
use module_image::{half, image, word};
use psp::{
    Psp, StopReason,
    io::{FileInfo, FileSystem, FileWrite, NOT_FOUND},
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

const ENTRY: u32 = 0x0880_4000;
const STUB: u32 = ENTRY + 0x180;
const CODE: u32 = ENTRY + 0x2000;
const PARAM: u32 = ENTRY + 0x4000;
const DATA: u32 = ENTRY + 0x6000;
const SAVE: &str = "ms0:/PSP/SAVEDATA/TEST99901ABC/DATA.BIN";

#[derive(Debug, Clone, Default)]
struct Storage(Rc<RefCell<BTreeMap<String, Vec<u8>>>>, Arc<AtomicU64>);
// Deterministic entropy is injected only in this synthetic test fixture. A shared
// sequence survives fresh Psp boots of the same virtual storage/console.
#[derive(Debug)]
struct TestCrypto(Arc<AtomicU64>);
impl psp::console_crypto::Host for TestCrypto {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), psp::console_crypto::Error> {
        let sequence = self.0.fetch_add(1, Ordering::Relaxed);
        for (i, b) in out.iter_mut().enumerate() {
            *b = sequence.to_le_bytes()[i % 8] ^ (i as u8).wrapping_mul(17);
        }
        Ok(())
    }
    fn per_console_key(&mut self) -> Result<[u8; 16], psp::console_crypto::Error> {
        Ok([0x80; 16])
    }
}
impl FileSystem for Storage {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        let map = self.0.borrow();
        if let Some(bytes) = map.get(path) {
            return Ok(FileInfo {
                size: bytes.len() as u64,
                is_directory: false,
            });
        }
        if path == "ms0:/"
            || path == "ms0:/PSP/SAVEDATA"
            || map.keys().any(|k| k.starts_with(&format!("{path}/")))
        {
            return Ok(FileInfo {
                size: 0,
                is_directory: true,
            });
        }
        Err(NOT_FOUND)
    }
    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        let map = self.0.borrow();
        let bytes = map.get(path).ok_or(NOT_FOUND)?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let count = data.len().min(bytes.len() - start);
        data[..count].copy_from_slice(&bytes[start..start + count]);
        Ok(count)
    }
    fn replace_files(&mut self, path: &str, files: &[FileWrite]) -> Result<(), u32> {
        let mut map = self.0.borrow_mut();
        for file in files {
            map.insert(format!("{path}/{}", file.name), file.bytes.clone());
        }
        Ok(())
    }
    fn free_space(&mut self, _: &str) -> Result<(u64, u64), u32> {
        Ok((1024 * 1024, 1024 * 1024))
    }
    fn is_read_only(&self, _: &str) -> bool {
        false
    }
}
fn li(code: &mut Vec<u32>, r: u32, value: u32) {
    code.push(0x3c00_0000 | r << 16 | value >> 16);
    code.push(0x3400_0000 | r << 21 | r << 16 | value & 0xffff);
}
fn call(code: &mut Vec<u32>, index: u32, arg: u32) {
    li(code, 4, arg);
    code.push(0x0c00_0000 | ((STUB + index * 8) >> 2 & 0x03ff_ffff));
    code.push(0);
}
fn machine(storage: Storage, mode: u32, bytes: &[u8]) -> Psp {
    let mut elf = image(ENTRY, false, "save-dialog", None, 0xd632_acdb);
    word(&mut elf, 0x16c, ENTRY + 0x100);
    word(&mut elf, 0x170, ENTRY + 0x128);
    for (at, name, count, nids, stub) in [
        (0x200, ENTRY + 0x130, 3, ENTRY + 0x158, STUB),
        (0x214, ENTRY + 0x140, 1, ENTRY + 0x164, STUB + 24),
    ] {
        word(&mut elf, at, name);
        elf[at + 8] = 5;
        half(&mut elf, at + 10, count);
        word(&mut elf, at + 12, nids);
        word(&mut elf, at + 16, stub);
    }
    elf[0x230..0x23b].copy_from_slice(b"sceUtility\0");
    elf[0x240..0x251].copy_from_slice(b"ThreadManForUser\0");
    for (i, nid) in [0x50c4_cd57, 0xd4b9_5ffb, 0x8874_dbe0, 0xcead_eb47]
        .into_iter()
        .enumerate()
    {
        word(&mut elf, 0x258 + i * 4, nid);
    }
    let mut psp = Psp::boot_elf(&elf).unwrap();
    psp.attach_console_crypto(Box::new(TestCrypto(storage.1.clone())))
        .unwrap();
    psp.attach_filesystem(Box::new(storage)).unwrap();
    let m = psp.memory_mut();
    m.fill(PARAM, 1536, 0).unwrap();
    for (offset, value) in [
        (0, 1480),
        (8, 1),
        (48, mode),
        (116, DATA),
        (120, 256),
        (124, bytes.len() as u32),
    ] {
        m.write_u32(PARAM + offset, value).unwrap();
    }
    m.load(PARAM + 60, b"TEST99901\0").unwrap();
    m.load(PARAM + 76, b"ABC\0").unwrap();
    m.load(PARAM + 100, b"DATA.BIN\0").unwrap();
    m.load(PARAM + 128, b"Example game\0").unwrap();
    m.load(DATA, bytes).unwrap();
    let mut code = Vec::new();
    call(&mut code, 0, PARAM);
    call(&mut code, 3, 200_000);
    let loop_at = code.len();
    call(&mut code, 1, 1);
    // One guest call crosses all scheduled press/release events in the test.
    call(&mut code, 3, 1_000_000);
    call(&mut code, 2, 0);
    code.push(0x2408_0003); // addiu t0,zero,3 (FINISHED)
    let at = code.len();
    code.push(0x1448_0000 | (((loop_at as isize - at as isize - 1) as u32) & 0xffff));
    code.push(0);
    code.push(0xd);
    let bytes: Vec<_> = code.into_iter().flat_map(u32::to_le_bytes).collect();
    psp.memory_mut().load(CODE, &bytes).unwrap();
    psp.cpu_mut().jump(CODE);
    psp
}
fn run(psp: &mut Psp) {
    let result = session::run(psp, 20_000, session::CaptureOptions::default()).unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(result.instructions, psp.instructions());
}
fn press(psp: &mut Psp, time: u64, button: u32) {
    assert!(psp.queue_input(time, button, 128, 128));
    assert!(psp.queue_input(time + 1, 0, 128, 128));
}

#[test]
fn guest_dialog_saves_then_fresh_machine_loads_with_short_presses_across_idle_jumps() {
    let storage = Storage::default();
    let mut psp = machine(storage.clone(), 3, b"first");
    press(&mut psp, 300_000, 0x4000);
    run(&mut psp);
    let cipher = storage.0.borrow()[SAVE].clone();
    assert_eq!(cipher.len(), 5 + 16);
    assert_ne!(&cipher[16..], b"first");
    let sfo = storage.0.borrow()["ms0:/PSP/SAVEDATA/TEST99901ABC/PARAM.SFO"].clone();
    psp::savedata::secure::verify_sfo(&sfo, 1, None).unwrap();
    assert_eq!(psp.memory().read_u32(PARAM + 28).unwrap(), 0);
    let mut load = machine(storage, 2, b"??????????");
    press(&mut load, 300_000, 0x4000);
    run(&mut load);
    assert_eq!(load.memory().read(DATA, 5).unwrap(), b"first");
    assert_eq!(load.memory().read_u32(PARAM + 124).unwrap(), 5);
}

#[test]
fn existing_save_survives_cancel_and_one_confirm_but_changes_after_two_confirmations() {
    let storage = Storage::default();
    let mut first = machine(storage.clone(), 3, b"first");
    press(&mut first, 300_000, 0x4000);
    run(&mut first);
    let original = storage.0.borrow().clone();
    assert_eq!(original[SAVE].len(), 5 + 16);
    assert_eq!(storage.1.load(Ordering::Relaxed), 1);
    let mut cancel = machine(storage.clone(), 3, b"cancelled");
    press(&mut cancel, 300_000, 0x2000);
    run(&mut cancel);
    assert_eq!(cancel.memory().read_u32(PARAM + 28).unwrap(), 1);
    assert_eq!(*storage.0.borrow(), original);
    assert_eq!(storage.1.load(Ordering::Relaxed), 1);
    let mut once = machine(storage.clone(), 3, b"once");
    press(&mut once, 300_000, 0x4000);
    let result = session::run(&mut once, 1000, session::CaptureOptions::default()).unwrap();
    assert_eq!(result.reason, StopReason::BudgetExhausted);
    assert_eq!(*storage.0.borrow(), original);
    assert_eq!(storage.1.load(Ordering::Relaxed), 1);
    let mut twice = machine(storage.clone(), 3, b"replacement");
    press(&mut twice, 300_000, 0x4000);
    press(&mut twice, 500_000, 0x4000);
    run(&mut twice);
    assert_eq!(twice.memory().read_u32(PARAM + 28).unwrap(), 0);
    let replacement = storage.0.borrow()[SAVE].clone();
    assert_eq!(replacement.len(), b"replacement".len() + 16);
    assert_ne!(replacement, original[SAVE]);
    assert_eq!(storage.1.load(Ordering::Relaxed), 2);
    // A fresh native machine must authenticate and decrypt the actual new file.
    let mut loaded = machine(storage, 2, &[b'?'; 32]);
    press(&mut loaded, 300_000, 0x4000);
    run(&mut loaded);
    assert_eq!(loaded.memory().read_u32(PARAM + 28).unwrap(), 0);
    assert_eq!(loaded.memory().read_u32(PARAM + 124).unwrap(), 11);
    assert_eq!(loaded.memory().read(DATA, 11).unwrap(), b"replacement");
    assert_eq!(loaded.memory().read(DATA + 11, 21).unwrap(), [b'?'; 21]);
}

fn awaiting_input_dialog() -> Psp {
    let mut psp = machine(Storage::default(), 3, b"pending");
    assert!(matches!(
        psp.run(20_000).unwrap().reason,
        StopReason::HostRequest { .. }
    ));
    assert!(psp.kernel().unwrap().clock_us >= 200_000);
    psp
}
#[test]
fn input_api_rejects_past_events_against_guest_time_before_devices_have_polled() {
    let mut psp = awaiting_input_dialog();
    let now = psp.kernel().unwrap().clock_us;
    assert!(!psp.queue_input(now - 1, 0x2000, 1, 2));
    assert_eq!(psp.controller_input(), Some((0, 128, 128)));
    assert!(psp.queue_input(now, 0x4000, 3, 4));
    assert_eq!(psp.drain_controller_changes(), [(now, 0x4000, 3, 4)]);
    assert_eq!(psp.controller_input(), Some((0x4000, 3, 4)));
}
#[test]
fn input_api_timestamps_live_input_at_guest_time_after_an_idle_jump() {
    let mut psp = awaiting_input_dialog();
    let now = psp.kernel().unwrap().clock_us;
    psp.set_input(0x4000, 20, 30);
    assert_eq!(psp.drain_controller_changes(), [(now, 0x4000, 20, 30)]);
    assert_eq!(psp.controller_input(), Some((0x4000, 20, 30)));
    assert!(psp.drain_controller_changes().is_empty());
}
#[test]
fn input_api_preserves_earlier_current_and_future_transitions_around_live_changes() {
    let mut psp = machine(Storage::default(), 3, b"pending");
    assert!(psp.queue_input(100_000, 0x2000, 1, 2));
    assert!(psp.queue_input(200_000, 0x4000, 3, 4));
    assert!(psp.queue_input(300_000, 0x8000, 5, 6));
    assert!(matches!(
        psp.run(20_000).unwrap().reason,
        StopReason::HostRequest { .. }
    ));
    let now = psp.kernel().unwrap().clock_us;
    psp.set_input(0x40, 20, 30);
    assert_eq!(
        psp.drain_controller_changes(),
        [
            (100_000, 0x2000, 1, 2),
            (200_000, 0x4000, 3, 4),
            (now, 0x40, 20, 30)
        ]
    );
    assert_eq!(psp.controller_input(), Some((0x40, 20, 30)));
    for _ in 0..100 {
        if psp.kernel().unwrap().clock_us > 300_000 {
            break;
        }
        psp.step().unwrap();
    }
    let later = psp.kernel().unwrap().clock_us;
    assert!(later > 300_000);
    psp.set_input(0x2000, 40, 50);
    assert_eq!(
        psp.drain_controller_changes(),
        [(300_000, 0x8000, 5, 6), (later, 0x2000, 40, 50)]
    );
    assert!(psp.queue_input(later, 0x1000, 60, 70));
    psp.set_input(0x4000, 80, 90);
    assert_eq!(
        psp.drain_controller_changes(),
        [(later, 0x1000, 60, 70), (later, 0x4000, 80, 90)]
    );
    assert_eq!(psp.controller_input(), Some((0x4000, 80, 90)));
}

#[test]
fn an_external_savedata_cancel_is_not_requested_again_by_a_fresh_console_session() {
    let storage = Storage::default();
    let mut p = machine(storage.clone(), 3, b"cancelled");
    let stopped = p.run(100000).unwrap();
    let StopReason::HostRequest {
        kind: psp::HostRequestKind::Savedata,
        token,
    } = stopped.reason
    else {
        panic!("{stopped:?}")
    };
    p.respond_savedata(token, psp::savedata::SavedataChoice::Cancel)
        .unwrap();
    assert!(p.kernel().unwrap().savedata.awaiting_response().is_none());
    assert!(p.kernel().unwrap().savedata.pending_request().is_some());
    let mut dialogs = session::Dialogs::default();
    dialogs.console = true;
    let result = session::run_with_dialogs(
        &mut p,
        1000,
        session::CaptureOptions::default(),
        &mut dialogs,
    )
    .unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 28).unwrap(), 1);
    assert!(storage.0.borrow().is_empty());
    assert_eq!(storage.1.load(Ordering::Relaxed), 0);
}
#[test]
fn an_external_savedata_cancel_cannot_be_replaced_by_a_later_overlay_confirm() {
    let storage = Storage::default();
    let mut p = machine(storage.clone(), 3, b"cancelled");
    let stopped = p.run(100000).unwrap();
    let StopReason::HostRequest {
        kind: psp::HostRequestKind::Savedata,
        token,
    } = stopped.reason
    else {
        panic!("{stopped:?}")
    };
    let mut dialogs = session::Dialogs::default();
    session::run_with_dialogs(&mut p, 0, session::CaptureOptions::default(), &mut dialogs).unwrap();
    p.respond_savedata(token, psp::savedata::SavedataChoice::Cancel)
        .unwrap();
    p.set_input(0x4000, 128, 128);
    let result = session::run_with_dialogs(
        &mut p,
        1000,
        session::CaptureOptions::default(),
        &mut dialogs,
    )
    .unwrap();
    assert_eq!(result.reason, StopReason::Break { code: 0 });
    assert_eq!(p.memory().read_u32(PARAM + 28).unwrap(), 1);
    assert!(storage.0.borrow().is_empty());
    assert_eq!(storage.1.load(Ordering::Relaxed), 0);
}
