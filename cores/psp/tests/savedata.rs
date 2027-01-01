#[path = "common/module_image.rs"]
mod module_image;
use psp::host::storage_fs;
use psp::{
    Cpu, Import, Memory,
    io::{FileSystem, FileWrite, Io},
    savedata::{Savedata, SavedataChoice, SavedataError, SavedataState},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
const PARAM: u32 = 0x0880_1000;
const DATA: u32 = 0x0880_4000;
const ICON: u32 = 0x0881_0000;
const LIST: u32 = 0x0882_0000;
const INIT: u32 = 0x50c4_cd57;
const UPDATE: u32 = 0xd4b9_5ffb;
const STATUS: u32 = 0x8874_dbe0;
const SHUTDOWN: u32 = 0x9790_b33c;
const SLOT: &str = "ms0:/PSP/SAVEDATA/TEST99901ABC";
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Fixture {
    root: PathBuf,
    iso: PathBuf,
    stick: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "sol-savedata-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let iso = root.join("disc.iso");
        let stick = root.join("stick");
        let mut b = vec![0; 64 * 2048];
        let p = &mut b[16 * 2048..17 * 2048];
        p[..7].copy_from_slice(b"\x01CD001\x01");
        p[881] = 1;
        fn both16(out: &mut [u8], n: u16) {
            out[..2].copy_from_slice(&n.to_le_bytes());
            out[2..].copy_from_slice(&n.to_be_bytes());
        }
        fn both32(out: &mut [u8], n: u32) {
            out[..4].copy_from_slice(&n.to_le_bytes());
            out[4..].copy_from_slice(&n.to_be_bytes());
        }
        both32(&mut p[80..88], 64);
        both16(&mut p[120..124], 1);
        both16(&mut p[124..128], 1);
        both16(&mut p[128..132], 2048);
        let r = &mut p[156..190];
        r[0] = 34;
        both32(&mut r[2..10], 20);
        both32(&mut r[10..18], 2048);
        r[25] = 2;
        both16(&mut r[28..32], 1);
        r[32] = 1;
        b[17 * 2048..17 * 2048 + 7].copy_from_slice(b"\xffCD001\x01");
        fs::write(&iso, b).unwrap();
        Self { root, iso, stick }
    }
    fn filesystem(&self) -> storage_fs::GameFs {
        storage_fs::GameFs::open(&self.iso, &self.stick).unwrap()
    }
    fn file(&self, name: &str) -> PathBuf {
        self.stick.join("PSP/SAVEDATA/TEST99901ABC").join(name)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
fn params(mode: u32, size: u32) -> Memory {
    let mut m = Memory::new();
    m.fill(PARAM, 1536, 0).unwrap();
    m.write_u32(PARAM, size).unwrap();
    m.write_u32(PARAM + 48, mode).unwrap();
    m.load(PARAM + 60, b"TEST99901\0").unwrap();
    m.load(PARAM + 76, b"ABC\0").unwrap();
    m.load(PARAM + 100, b"DATA.BIN\0").unwrap();
    m.write_u32(PARAM + 116, DATA).unwrap();
    m.write_u32(PARAM + 120, 256).unwrap();
    m.write_u32(PARAM + 124, 5).unwrap();
    m.load(DATA, b"first").unwrap();
    m.load(PARAM + 128, b"Example game\0").unwrap();
    m.load(PARAM + 256, b"Slot ABC\0").unwrap();
    m.load(PARAM + 384, b"Independent fixture\0").unwrap();
    m.write_u8(PARAM + 1408, 1).unwrap();
    m
}
fn invoke(
    s: &mut Savedata,
    fs: Option<&mut dyn FileSystem>,
    m: &mut Memory,
    nid: u32,
    arg: u32,
    now: u64,
) -> Result<u32, SavedataError> {
    let mut c = Cpu::new(0);
    c.r[4] = arg;
    s.invoke(
        &Import {
            library: "sceUtility".into(),
            nid,
            stub: 0,
        },
        &c,
        m,
        fs,
        now,
    )
}
fn run(s: &mut Savedata, fs: &mut dyn FileSystem, m: &mut Memory) -> Result<u32, SavedataError> {
    assert_eq!(invoke(s, Some(fs), m, INIT, PARAM, 0)?, 0);
    assert_eq!(invoke(s, Some(fs), m, STATUS, 0, 0)?, 1);
    assert_eq!(invoke(s, Some(fs), m, STATUS, 0, 200_000)?, 2);
    invoke(s, Some(fs), m, UPDATE, 1, 200_000)
}
fn result(m: &Memory) -> u32 {
    m.read_u32(PARAM + 28).unwrap()
}
fn seed(f: &Fixture) -> storage_fs::GameFs {
    let mut fs = f.filesystem();
    let mut m = params(1, 1480);
    assert_eq!(
        run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap(),
        0
    );
    assert_eq!(result(&m), 0);
    fs
}

#[test]
fn plain_autosave_persists_data_sfo_and_metadata_across_a_fresh_filesystem() {
    let f = Fixture::new();
    let fs = seed(&f);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
    let sfo = fs::read(f.file("PARAM.SFO")).unwrap();
    assert_eq!(&sfo[..4], b"\0PSF");
    drop(fs);
    let mut fs = f.filesystem();
    let mut m = params(0, 1480);
    m.fill(DATA, 256, 0xa5).unwrap();
    let mut s = Savedata::local_plain();
    run(&mut s, &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(m.read(DATA, 5).unwrap(), b"first");
    assert_eq!(m.read(DATA + 5, 251).unwrap(), [0xa5; 251]);
    assert_eq!(m.read_u32(PARAM + 124).unwrap(), 5);
    assert_eq!(m.read_u32(PARAM + 52).unwrap(), 1021);
    assert_eq!(m.read(PARAM + 128, 13).unwrap(), b"Example game\0");
    assert_eq!(s.state(), SavedataState::Finished);
}
#[test]
fn overwrite_commits_the_whole_save_and_preserves_unmentioned_files() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    fs::write(f.file("KEEP.DAT"), b"other file").unwrap();
    let mut m = params(1, 1480);
    m.load(DATA, b"replacement").unwrap();
    m.write_u32(PARAM + 124, 11).unwrap();
    m.load(PARAM + 256, b"Updated title\0").unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"replacement");
    assert_eq!(fs::read(f.file("KEEP.DAT")).unwrap(), b"other file");
    let actual: u64 = fs::read_dir(f.file(""))
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    let (free, capacity) = fs.free_space("ms0:/").unwrap();
    assert_eq!(capacity - free, actual);
}
#[test]
fn dialog_fsm_requires_update_and_shutdown_and_rejects_busy_init() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(1, 1480);
    m.write_u32(PARAM + 28, 0x12345678).unwrap();
    let mut s = Savedata::local_plain();
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, STATUS, 0, 0).unwrap(),
        0x80110005
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, SHUTDOWN, 0, 0).unwrap(),
        0x80110005
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, INIT, PARAM, 0).unwrap(),
        0
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, INIT, PARAM, 1).unwrap(),
        0x80110001
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 1).unwrap(),
        0x80110001
    );
    for now in [200_000, 300_000, 900_000] {
        assert_eq!(
            invoke(&mut s, Some(&mut fs), &mut m, STATUS, 0, now).unwrap(),
            2
        );
    }
    assert_eq!(result(&m), 0x12345678);
    assert!(!f.file("DATA.BIN").exists());
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 900_000).unwrap(),
        0
    );
    assert_eq!(s.get_status(900_000), 3);
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 900_000).unwrap(),
        0x80110001
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, SHUTDOWN, 0, 900_000).unwrap(),
        0
    );
    assert_eq!(s.get_status(900_000), 4);
    assert_eq!(s.get_status(902_000), 0);
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 902_000).unwrap(),
        0x80110001
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, SHUTDOWN, 0, 902_000).unwrap(),
        0x80110001
    );
    assert_eq!(
        invoke(&mut s, Some(&mut fs), &mut m, INIT, PARAM, 902_000).unwrap(),
        0
    );
}

#[test]
fn failed_init_does_not_claim_the_current_utility_dialog_type() {
    // pspautotests utility/dialog/status.expected: boot and failed Init leave
    // every dialog GetStatus at WRONG_TYPE, not NONE.
    let mut s = Savedata::local_plain();
    let mut m = params(1, 4);
    for nid in [STATUS, UPDATE, SHUTDOWN] {
        assert_eq!(invoke(&mut s, None, &mut m, nid, 0, 0).unwrap(), 0x80110005);
    }
    assert_eq!(
        invoke(&mut s, None, &mut m, INIT, PARAM, 0).unwrap(),
        0x80110004
    );
    assert_eq!(s.get_status(300000), 0x80110005);
    assert_eq!(s.state(), SavedataState::None);
    assert_eq!(result(&m), 0);
}
#[test]
fn no_data_and_no_memory_stick_are_real_errors_with_untouched_output() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(0, 1536);
    m.write_u8(PARAM + 1500, 1).unwrap();
    m.fill(DATA, 256, 0xa5).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x80110307);
    assert_eq!(m.read(DATA, 256).unwrap(), [0xa5; 256]);
    assert_eq!(m.read_u32(PARAM + 124).unwrap(), 5);
    let mut s = Savedata::local_plain();
    assert_eq!(invoke(&mut s, None, &mut m, INIT, PARAM, 0).unwrap(), 0);
    assert_eq!(invoke(&mut s, None, &mut m, UPDATE, 1, 200_000).unwrap(), 0);
    assert_eq!(result(&m), 0x80110301);
}
#[test]
fn missing_data_file_differs_from_missing_slot() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    fs::remove_file(f.file("DATA.BIN")).unwrap();
    let mut m = params(0, 1480);
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x80110309);
}
#[test]
fn short_load_buffer_and_broken_sfo_never_partially_overwrite_guest_data() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    for broken in [false, true] {
        if broken {
            fs::write(f.file("PARAM.SFO"), b"invalid SFO").unwrap();
        }
        let mut m = params(0, 1480);
        m.fill(DATA, 256, 0xa5).unwrap();
        if !broken {
            m.write_u32(PARAM + 120, 4).unwrap();
        }
        run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
        assert_eq!(result(&m), 0x80110306);
        assert_eq!(m.read(DATA, 256).unwrap(), [0xa5; 256]);
        assert_eq!(m.read_u32(PARAM + 124).unwrap(), 0);
    }
}
#[test]
fn invalid_savedata_buffers_fail_before_any_host_change() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let before = fs::read(f.file("PARAM.SFO")).unwrap();
    for case in 0..3 {
        let mut m = params(1, 1480);
        match case {
            0 => m.write_u32(PARAM + 116, 0x7fff_fff0).unwrap(),
            1 => m.write_u32(PARAM + 124, 257).unwrap(),
            _ => {
                m.write_u32(PARAM + 1412, ICON).unwrap();
                m.write_u32(PARAM + 1416, 4).unwrap();
                m.write_u32(PARAM + 1420, 5).unwrap();
            }
        }
        run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
        assert_eq!(result(&m), if case == 0 { 0x80110388 } else { 0x80110328 });
        assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
        assert_eq!(fs::read(f.file("PARAM.SFO")).unwrap(), before);
    }
}
#[test]
fn init_rejects_bad_sizes_unmapped_structs_and_path_traversal_atomically() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    for (offset, bad) in [
        (60, b"../escape\0".as_slice()),
        (76, b"../slot\0"),
        (100, b"../file\0"),
    ] {
        let mut m = params(1, 1480);
        m.load(PARAM + offset, bad).unwrap();
        m.write_u32(PARAM + 28, 0xa5a5a5a5).unwrap();
        let mut s = Savedata::local_plain();
        assert_eq!(
            invoke(&mut s, Some(&mut fs), &mut m, INIT, PARAM, 0).unwrap(),
            0x80110004
        );
        assert_eq!(s.state(), SavedataState::None);
        assert_eq!(result(&m), 0xa5a5a5a5);
    }
    let mut m = params(1, 1480);
    m.write_u32(PARAM, 1476).unwrap();
    assert_eq!(
        invoke(
            &mut Savedata::local_plain(),
            Some(&mut fs),
            &mut m,
            INIT,
            PARAM,
            0
        )
        .unwrap(),
        0x80110004
    );
    m.write_u32(0x09ff_fffc, 1536).unwrap();
    assert_eq!(
        invoke(
            &mut Savedata::local_plain(),
            Some(&mut fs),
            &mut m,
            INIT,
            0x09ff_fffc,
            0
        )
        .unwrap(),
        0x80110002
    );
    assert!(!f.file("DATA.BIN").exists());
}
#[test]
fn secure_request_never_creates_or_overwrites_a_plain_save() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let before = fs::read(f.file("PARAM.SFO")).unwrap();
    for offset in [1500, 1516] {
        let mut m = params(1, 1536);
        m.write_u32(PARAM + offset, 1).unwrap();
        assert!(matches!(
            run(&mut Savedata::local_plain(), &mut fs, &mut m),
            Err(SavedataError::Unsupported(_))
        ));
        assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
        assert_eq!(fs::read(f.file("PARAM.SFO")).unwrap(), before);
    }
}
fn encrypted_sfo() -> Vec<u8> {
    let key = b"SAVEDATA_PARAMS\0";
    let data = (36 + key.len() + 3) & !3;
    let mut b = vec![0; data + 128];
    b[..4].copy_from_slice(b"\0PSF");
    b[4..8].copy_from_slice(&0x101u32.to_le_bytes());
    b[8..12].copy_from_slice(&36u32.to_le_bytes());
    b[12..16].copy_from_slice(&(data as u32).to_le_bytes());
    b[16..20].copy_from_slice(&1u32.to_le_bytes());
    b[22..24].copy_from_slice(&4u16.to_le_bytes());
    b[24..28].copy_from_slice(&128u32.to_le_bytes());
    b[28..32].copy_from_slice(&128u32.to_le_bytes());
    b[36..36 + key.len()].copy_from_slice(key);
    b[data] = 1;
    b
}
#[test]
fn encrypted_sfo_is_unsupported_before_guest_data_or_host_data_is_changed() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let encrypted = encrypted_sfo();
    fs::write(f.file("PARAM.SFO"), &encrypted).unwrap();
    for mode in [0, 1] {
        let mut m = params(mode, 1480);
        m.fill(DATA, 256, 0xa5).unwrap();
        m.write_u32(PARAM + 28, 0x12345678).unwrap();
        assert!(matches!(
            run(&mut Savedata::local_plain(), &mut fs, &mut m),
            Err(SavedataError::Unsupported(_))
        ));
        assert_eq!(m.read(DATA, 256).unwrap(), [0xa5; 256]);
        assert_eq!(result(&m), 0x12345678);
        assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
        assert_eq!(fs::read(f.file("PARAM.SFO")).unwrap(), encrypted);
    }
}
#[test]
fn icons_roundtrip_and_invalid_later_output_leave_the_main_load_buffer_untouched() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(1, 1480);
    m.load(ICON, b"icon bytes").unwrap();
    m.write_u32(PARAM + 1412, ICON).unwrap();
    m.write_u32(PARAM + 1416, 32).unwrap();
    m.write_u32(PARAM + 1420, 10).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(fs::read(f.file("ICON0.PNG")).unwrap(), b"icon bytes");
    let mut m = params(0, 1480);
    m.fill(DATA, 256, 0xa5).unwrap();
    m.write_u32(PARAM + 1412, 0x7fff_fff0).unwrap();
    m.write_u32(PARAM + 1416, 32).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x80110308);
    assert_eq!(m.read(DATA, 256).unwrap(), [0xa5; 256]);
    m = params(0, 1480);
    m.write_u32(PARAM + 1412, ICON).unwrap();
    m.write_u32(PARAM + 1416, 32).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(m.read(ICON, 10).unwrap(), b"icon bytes");
    assert_eq!(m.read_u32(PARAM + 1420).unwrap(), 10);
}

#[test]
fn plain_load_ignores_null_optional_media_output_even_with_nonzero_capacity() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let media = [
        ("ICON0.PNG", 1412),
        ("ICON1.PMF", 1428),
        ("PIC1.PNG", 1444),
        ("SND0.AT3", 1460),
    ];
    let mut m = params(0, 1480);
    m.fill(DATA, 256, 0xa5).unwrap();
    for (name, offset) in media {
        fs::write(f.file(name), b"media").unwrap();
        m.write_u32(PARAM + offset, 0).unwrap();
        m.write_u32(PARAM + offset + 4, 0x40000).unwrap();
    }
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(m.read(DATA, 5).unwrap(), b"first");
    assert_eq!(m.read(DATA + 5, 251).unwrap(), [0xa5; 251]);
    for (_, offset) in media {
        assert_eq!(m.read_u32(PARAM + offset + 8).unwrap(), 5);
    }
}
#[test]
fn interactive_save_waits_for_a_valid_host_choice_and_abort_never_writes() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(3, 1480);
    let mut s = Savedata::local_plain();
    run(&mut s, &mut fs, &mut m).unwrap();
    assert_eq!(s.get_status(999999), 2);
    assert!(!f.file("DATA.BIN").exists());
    let p = s.pending_request().unwrap().clone();
    assert!(matches!(
        s.respond(p.token + 1, SavedataChoice::Cancel),
        Err(SavedataError::InvalidChoice)
    ));
    assert!(matches!(
        s.respond(
            p.token,
            SavedataChoice::Select {
                slot: "OTHER".into(),
                overwrite_confirmed: false
            }
        ),
        Err(SavedataError::InvalidChoice)
    ));
    s.abort(p.token).unwrap();
    invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 999999).unwrap();
    assert_eq!(result(&m), 1);
    assert!(!f.file("DATA.BIN").exists());
    assert!(s.pending_request().is_none());
}
#[test]
fn interactive_overwrite_requires_confirmation_then_performs_real_io() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let mut m = params(3, 1480);
    m.load(DATA, b"other").unwrap();
    let mut s = Savedata::local_plain();
    run(&mut s, &mut fs, &mut m).unwrap();
    let token = s.pending_request().unwrap().token;
    assert!(
        s.respond(
            token,
            SavedataChoice::Select {
                slot: "ABC".into(),
                overwrite_confirmed: false
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
    s.respond(
        token,
        SavedataChoice::Select {
            slot: "ABC".into(),
            overwrite_confirmed: true,
        },
    )
    .unwrap();
    invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 200000).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"other");
    let mut m = params(2, 1480);
    m.fill(DATA, 256, 0xa5).unwrap();
    let mut s = Savedata::local_plain();
    run(&mut s, &mut fs, &mut m).unwrap();
    let token = s.pending_request().unwrap().token;
    s.respond(
        token,
        SavedataChoice::Select {
            slot: "ABC".into(),
            overwrite_confirmed: false,
        },
    )
    .unwrap();
    invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 200000).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(m.read(DATA, 5).unwrap(), b"other");
}
#[test]
fn list_save_preserves_the_guest_order_and_does_not_invent_a_slot() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(5, 1480);
    m.write_u32(PARAM + 96, LIST).unwrap();
    m.fill(LIST, 60, 0).unwrap();
    m.load(LIST, b"B\0").unwrap();
    m.load(LIST + 20, b"A\0").unwrap();
    let mut s = Savedata::local_plain();
    run(&mut s, &mut fs, &mut m).unwrap();
    let pending = s.pending_request().unwrap();
    assert_eq!(
        pending
            .slots
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["B", "A"]
    );
    let token = pending.token;
    assert!(
        s.respond(
            token,
            SavedataChoice::Select {
                slot: "C".into(),
                overwrite_confirmed: false
            }
        )
        .is_err()
    );
    s.respond(
        token,
        SavedataChoice::Select {
            slot: "B".into(),
            overwrite_confirmed: false,
        },
    )
    .unwrap();
    invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 200000).unwrap();
    assert_eq!(
        fs::read(f.stick.join("PSP/SAVEDATA/TEST99901B/DATA.BIN")).unwrap(),
        b"first"
    );
    assert_eq!(m.read(PARAM + 76, 2).unwrap(), b"B\0");
}
#[test]
fn batch_validation_failure_preserves_existing_save_and_capacity() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let before = fs.free_space("ms0:/").unwrap();
    assert!(
        fs.replace_files(
            SLOT,
            &[
                FileWrite {
                    name: "DATA.BIN".into(),
                    bytes: b"changed".to_vec()
                },
                FileWrite {
                    name: "../escape".into(),
                    bytes: b"no".to_vec()
                }
            ]
        )
        .is_err()
    );
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
    assert_eq!(fs.free_space("ms0:/").unwrap(), before);
    assert_eq!(
        fs::read_dir(f.stick.join("PSP/SAVEDATA")).unwrap().count(),
        1
    );
}
#[test]
fn savedata_through_io_refreshes_file_sizes_without_consuming_the_open_cursor() {
    let f = Fixture::new();
    drop(seed(&f));
    let mut io = Io::new();
    io.attach(Box::new(f.filesystem()));
    let mut m = params(1, 1480);
    m.load(PARAM + 1600, format!("{SLOT}/DATA.BIN\0").as_bytes())
        .unwrap();
    let mut c = Cpu::new(0);
    c.r[4..7].copy_from_slice(&[PARAM + 1600, 1, 0]);
    io.invoke(
        &Import {
            library: "IoFileMgrForUser".into(),
            nid: 0x109f50bc,
            stub: 0,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    let fd = c.r[2];
    assert_eq!(fd, 3);
    c.r[4..7].copy_from_slice(&[fd, 2, 0]);
    io.invoke(
        &Import {
            library: "IoFileMgrForUser".into(),
            nid: 0x68963324,
            stub: 0,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    m.load(DATA, b"replacement").unwrap();
    m.write_u32(PARAM + 124, 11).unwrap();
    let mut s = Savedata::local_plain();
    c.r[4] = PARAM;
    assert_eq!(
        s.invoke_with_io(
            &Import {
                library: "sceUtility".into(),
                nid: INIT,
                stub: 0
            },
            &c,
            &mut m,
            &mut io,
            0
        )
        .unwrap(),
        0
    );
    c.r[4] = 1;
    assert_eq!(
        s.invoke_with_io(
            &Import {
                library: "sceUtility".into(),
                nid: UPDATE,
                stub: 0
            },
            &c,
            &mut m,
            &mut io,
            200000
        )
        .unwrap(),
        0
    );
    c.r[4..7].copy_from_slice(&[fd, ICON, 20]);
    io.invoke(
        &Import {
            library: "IoFileMgrForUser".into(),
            nid: 0x6a638d83,
            stub: 0,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    assert_eq!(c.r[2], 9);
    assert_eq!(m.read(ICON, 9).unwrap(), b"placement");
}

#[test]
fn malformed_sfo_tables_never_panic_or_commit_any_part_of_a_load() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let original = fs::read(f.file("PARAM.SFO")).unwrap();
    for offset in [8, 12, 16, 24, 28, 32] {
        let mut broken = original.clone();
        broken[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        fs::write(f.file("PARAM.SFO"), broken).unwrap();
        let mut m = params(0, 1480);
        m.fill(DATA, 256, 0xa5).unwrap();
        run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
        assert_eq!(result(&m), 0x80110306, "SFO field {offset}");
        assert_eq!(m.read(DATA, 256).unwrap(), [0xa5; 256]);
    }
}

#[test]
fn changed_dialog_parameters_invalidate_the_old_host_choice_before_any_save() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(3, 1480);
    let mut s = Savedata::local_plain();
    run(&mut s, &mut fs, &mut m).unwrap();
    let old = s.pending_request().unwrap().token;
    s.respond(
        old,
        SavedataChoice::Select {
            slot: "ABC".into(),
            overwrite_confirmed: false,
        },
    )
    .unwrap();
    m.load(PARAM + 76, b"XYZ\0").unwrap();
    invoke(&mut s, Some(&mut fs), &mut m, UPDATE, 1, 200000).unwrap();
    let current = s.pending_request().unwrap();
    assert_ne!(current.token, old);
    assert_eq!(current.slots[0].name, "XYZ");
    assert!(!f.file("DATA.BIN").exists());
    assert!(!f.stick.join("PSP/SAVEDATA/TEST99901XYZ/DATA.BIN").exists());
    assert!(s.respond(old, SavedataChoice::Cancel).is_err());
}

fn kernel(m: &mut Memory) -> (psp::kernel::Kernel, Cpu) {
    let mut c = Cpu::new(DATA);
    let mut k = psp::kernel::Kernel::boot(
        &mut c,
        m,
        &[psp::LoadedSegment {
            address: PARAM,
            size: 0x20000,
            flags: 7,
        }],
        DATA + 0x100,
    )
    .unwrap();
    k.savedata = Savedata::local_plain();
    (k, c)
}

#[test]
fn kernel_savedata_routes_real_filesystem_results_and_virtual_clock_transitions() {
    let f = Fixture::new();
    let mut m = params(1, 1480);
    let (mut k, mut c) = kernel(&mut m);
    k.io.attach(Box::new(f.filesystem()));
    for (nid, argument, expected) in [(STATUS, 0, 0x80110005), (INIT, PARAM, 0), (STATUS, 0, 1)] {
        let import = Import {
            library: "sceUtility".into(),
            nid,
            stub: DATA,
        };
        assert!(psp::kernel::Kernel::supports(&import));
        c.r[4] = argument;
        k.invoke(&import, &mut c, &mut m).unwrap();
        assert_eq!(c.r[2], expected);
    }
    k.advance_cycles(44_400_000);
    assert_eq!(k.savedata.get_status(k.clock_us), 2);
    c.r[4] = 1;
    k.invoke(
        &Import {
            library: "sceUtility".into(),
            nid: UPDATE,
            stub: DATA,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    assert_eq!(c.r[2], 0);
    assert_eq!(result(&m), 0);
    assert_eq!(k.savedata.state(), SavedataState::Finished);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), b"first");
}

#[test]
fn kernel_savedata_keeps_secure_operations_explicit_and_transactional() {
    let f = Fixture::new();
    let mut m = params(1, 1536);
    m.write_u8(PARAM + 1500, 1).unwrap();
    let (mut k, mut c) = kernel(&mut m);
    k.io.attach(Box::new(f.filesystem()));
    c.r[4] = PARAM;
    k.invoke(
        &Import {
            library: "sceUtility".into(),
            nid: INIT,
            stub: DATA,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    k.advance_cycles(44_400_000);
    c.r[4] = 1;
    assert!(matches!(
        k.invoke(
            &Import {
                library: "sceUtility".into(),
                nid: UPDATE,
                stub: DATA
            },
            &mut c,
            &mut m
        ),
        Err(psp::kernel::KernelError::Savedata(
            SavedataError::Unsupported(_)
        ))
    ));
    assert!(!f.file("DATA.BIN").exists());
    assert_eq!(k.savedata.state(), SavedataState::Visible);
}

#[test]
fn sizes_uses_real_card_capacity_and_hardware_cluster_accounting() {
    // pspautotests sizes.expected: three small files plus directory = four
    // clusters; directory, SFO and one new small file = three clusters.
    let f = Fixture::new();
    let mut fs = seed(&f);
    fs::write(f.file("OTHER.BIN"), [1; 16]).unwrap();
    let free = fs.free_space("ms0:/").unwrap().0;
    let mut m = params(8, 1536);
    m.fill(ICON, 256, 0xa5).unwrap();
    m.write_u32(PARAM + 1488, ICON).unwrap();
    m.write_u32(PARAM + 1492, ICON + 32).unwrap();
    m.write_u32(PARAM + 1496, ICON + 128).unwrap();
    m.fill(ICON + 32, 64, 0).unwrap();
    m.load(ICON + 32, b"TEST99901\0").unwrap();
    m.load(ICON + 48, b"ABC\0").unwrap();
    // SIZES reads lengths only; it must not dereference the data pointer.
    m.write_u32(PARAM + 116, 1).unwrap();
    m.load(PARAM + 76, b"IGNORED\0").unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(m.read_u32(ICON).unwrap(), 32768);
    assert_eq!(m.read_u32(ICON + 4).unwrap(), (free / 32768) as u32);
    assert_eq!(m.read_u32(ICON + 8).unwrap(), (free / 1024) as u32);
    assert_eq!(m.read_u32(ICON + 68).unwrap(), 4);
    assert_eq!(m.read_u32(ICON + 72).unwrap(), 128);
    assert_eq!(m.read(ICON + 76, 8).unwrap(), b"128 KB\0\0");
    assert_eq!(m.read_u32(ICON + 128).unwrap(), 3);
    assert_eq!(m.read(ICON + 136, 8).unwrap(), b"96 KB\0\0\0");
    assert_eq!(m.read(ICON + 20, 12).unwrap(), [0xa5; 12]);
    assert!(!f.file("IGNORED").exists());
}

#[test]
fn sizes_missing_slot_still_returns_free_and_required_space_without_writing_files() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(8, 1536);
    m.fill(ICON, 160, 0xa5).unwrap();
    m.fill(ICON + 32, 64, 0).unwrap();
    m.load(ICON + 32, b"TEST99901\0").unwrap();
    m.load(ICON + 48, b"ABC\0").unwrap();
    for (offset, pointer) in [(1488, ICON), (1492, ICON + 32), (1496, ICON + 128)] {
        m.write_u32(PARAM + offset, pointer).unwrap();
    }
    m.write_u8(PARAM + 1500, 1).unwrap();
    m.write_u32(PARAM + 124, 32768).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x801103c7);
    assert_eq!(m.read_u32(ICON + 4).unwrap(), 65536);
    assert_eq!(m.read(ICON + 68, 28).unwrap(), [0; 28]);
    // Secure allocation includes a 16-byte header, while crypto I/O is unsupported.
    assert_eq!(m.read_u32(ICON + 128).unwrap(), 4);
    assert_eq!(
        fs::read_dir(f.stick.join("PSP/SAVEDATA")).unwrap().count(),
        0
    );
}

#[test]
fn sizes_validates_every_output_before_any_partial_write() {
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(8, 1536);
    m.fill(ICON, 128, 0xa5).unwrap();
    m.write_u32(PARAM + 1488, ICON).unwrap();
    m.write_u32(PARAM + 1496, 0x09fffff0).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x801103c8);
    assert_eq!(m.read(ICON, 128).unwrap(), [0xa5; 128]);
}

fn id_list(m: &mut Memory, max: u32, table: u32, pattern: &str) {
    m.fill(PARAM + 76, 20, 0).unwrap();
    m.load(PARAM + 76, pattern.as_bytes()).unwrap();
    m.write_u32(PARAM + 1524, ICON).unwrap();
    m.write_u32(ICON, max).unwrap();
    m.write_u32(ICON + 4, 0x12345678).unwrap();
    m.write_u32(ICON + 8, table).unwrap();
}

#[test]
fn list_matches_hardware_question_and_star_filters_and_returns_real_slots() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    for name in ["TEST99901AXC", "TEST99901OTHER", "FOREIGN01ABC", "żółw"] {
        fs::create_dir(f.stick.join("PSP/SAVEDATA").join(name)).unwrap();
    }
    fs::write(
        f.stick.join("PSP/SAVEDATA/TEST99901FILE"),
        b"not a directory",
    )
    .unwrap();
    for (pattern, expected) in [("A?C", 2), ("A*", 2), ("ABC", 1), ("NOTHING*", 0)] {
        let mut m = params(11, 1536);
        m.fill(LIST, 10 * 72, 0xa5).unwrap();
        id_list(&mut m, 10, LIST, pattern);
        // A secure key does not make metadata enumeration require decryption.
        m.write_u8(PARAM + 1500, 1).unwrap();
        run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
        assert_eq!(result(&m), 0);
        assert_eq!(m.read_u32(ICON + 4).unwrap(), expected);
        if expected != 0 {
            assert_eq!(m.read_u32(LIST).unwrap(), 0x11ff);
            assert_eq!(m.read(LIST + 4, 48).unwrap(), [0; 48]);
            assert_eq!(m.read(LIST + 52, 4).unwrap(), b"ABC\0");
        }
        assert_eq!(m.read(LIST + expected * 72, 72).unwrap(), [0xa5; 72]);
    }
}

#[test]
fn list_validates_full_capacity_and_handles_zero_capacity_without_touching_entries() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    for (max, entries, expected) in [
        (2, 0x09ffffb8, 0x80110328),
        (u32::MAX, LIST, 0x80110328),
        (0, 0, 0),
    ] {
        let mut m = params(11, 1536);
        m.fill(LIST, 144, 0xa5).unwrap();
        id_list(&mut m, max, entries, "*");
        run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
        assert_eq!(result(&m), expected);
        assert_eq!(m.read(LIST, 144).unwrap(), [0xa5; 144]);
        assert_eq!(
            m.read_u32(ICON + 4).unwrap(),
            if expected == 0 { 0 } else { 0x12345678 }
        );
    }
    let mut m = params(11, 1536);
    id_list(&mut m, 1, LIST, "*");
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(m.read_u32(ICON + 4).unwrap(), 1);
}

#[test]
fn query_no_card_errors_and_button_swap_follow_their_own_abi() {
    for (mode, expected) in [(8, 0x801103c1), (11, 0x80110321)] {
        let mut m = params(mode, 1536);
        let mut s = Savedata::local_plain();
        invoke(&mut s, None, &mut m, INIT, PARAM, 0).unwrap();
        invoke(&mut s, None, &mut m, UPDATE, 1, 200000).unwrap();
        assert_eq!(result(&m), expected);
    }
    let f = Fixture::new();
    let mut fs = f.filesystem();
    for (swap, cross) in [(0, false), (1, true), (2, false)] {
        let mut m = params(3, 1536);
        m.write_u32(PARAM + 8, swap).unwrap();
        let mut s = Savedata::local_plain();
        run(&mut s, &mut fs, &mut m).unwrap();
        assert_eq!(s.pending_request().unwrap().confirm_cross, cross);
    }
}

#[test]
fn pending_savedata_stops_psp_run_before_later_guest_delays_until_the_host_responds() {
    use module_image::{half, image, word};
    use psp::{Psp, StopReason};
    const ENTRY: u32 = 0x0890_4000;
    const CODE: u32 = ENTRY + 0x1800;
    const STUB: u32 = ENTRY + 0x800;
    let mut bytes = image(ENTRY, false, "savedata_boundary", None, 0xd632acdb);
    bytes.resize(0x1100, 0);
    word(&mut bytes, 68, 0x1000);
    word(&mut bytes, 72, 0x4000);
    word(&mut bytes, 0x16c, ENTRY + 0x200);
    word(&mut bytes, 0x170, ENTRY + 0x228);
    for (index, (library, nids)) in [
        (b"sceUtility\0".as_slice(), vec![INIT, UPDATE]),
        (b"ThreadManForUser\0".as_slice(), vec![0xceadeb47]),
    ]
    .into_iter()
    .enumerate()
    {
        let at = 0x300 + index * 20;
        let name = 0x500 + index * 32;
        let first = if index == 0 { 0 } else { 2 };
        word(&mut bytes, at, ENTRY + name as u32 - 0x100);
        bytes[at + 8] = 5;
        half(&mut bytes, at + 10, nids.len() as u16);
        word(&mut bytes, at + 12, ENTRY + 0x600 + first * 4);
        word(&mut bytes, at + 16, STUB + first * 8);
        bytes[name..name + library.len()].copy_from_slice(library);
        for (i, nid) in nids.into_iter().enumerate() {
            word(&mut bytes, 0x700 + (first as usize + i) * 4, nid);
        }
    }
    let mut p = Psp::boot_elf(&bytes).unwrap();
    p.attach_console_crypto(Box::new(TestCrypto)).unwrap();
    let f = Fixture::new();
    p.attach_filesystem(Box::new(f.filesystem())).unwrap();
    let m = params(3, 1480);
    p.memory_mut()
        .load(PARAM, &m.read_copy(PARAM, 1536).unwrap())
        .unwrap();
    p.memory_mut().load(DATA, b"first").unwrap();
    let mut code = Vec::<u32>::new();
    let call = |code: &mut Vec<u32>, index: u32, arg: u32| {
        code.extend([
            0x3c040000 | arg >> 16,
            0x34840000 | arg & 0xffff,
            0x0c000000 | ((STUB + index * 8) >> 2 & 0x03ffffff),
            0,
        ]);
    };
    call(&mut code, 0, PARAM);
    call(&mut code, 2, 200000);
    call(&mut code, 1, 1); // Opens the host request.
    call(&mut code, 2, 5000000); // Must remain unexecuted while awaiting response.
    call(&mut code, 1, 1); // Commits the actual selected save after response.
    code.push(0x0000000d);
    p.memory_mut()
        .load(
            CODE,
            &code
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect::<Vec<_>>(),
        )
        .unwrap();
    p.cpu_mut().jump(CODE);
    let result = p.run(1000000).unwrap();
    let StopReason::HostRequest {
        kind: psp::HostRequestKind::Savedata,
        token,
    } = result.reason
    else {
        panic!("{result:?}");
    };
    assert!(result.instructions < 100);
    let clock = p.kernel().unwrap().clock_us;
    assert!((200000..201000).contains(&clock));
    assert!(!f.file("DATA.BIN").exists());
    let pc = p.cpu().pc;
    let stopped = p.run(1000000).unwrap();
    assert_eq!(
        stopped.reason,
        StopReason::HostRequest {
            kind: psp::HostRequestKind::Savedata,
            token
        }
    );
    assert_eq!(stopped.instructions, 0);
    assert_eq!(p.cpu().pc, pc);
    assert_eq!(p.kernel().unwrap().clock_us, clock);
    p.respond_savedata(
        token,
        SavedataChoice::Select {
            slot: "ABC".into(),
            overwrite_confirmed: false,
        },
    )
    .unwrap();
    assert!(p.kernel().unwrap().savedata.awaiting_response().is_none());
    assert_eq!(p.run(1000).unwrap().reason, StopReason::Break { code: 0 });
    assert!(p.kernel().unwrap().clock_us >= clock + 5000000);
    assert_eq!(p.memory().read_u32(PARAM + 28).unwrap(), 0);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap().len(), 21);
}

#[derive(Debug)]
struct TestCrypto;
impl psp::console_crypto::Host for TestCrypto {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), psp::console_crypto::Error> {
        for (i, b) in out.iter_mut().enumerate() {
            *b = 0x40 + i as u8;
        }
        Ok(())
    }
    fn per_console_key(&mut self) -> Result<[u8; 16], psp::console_crypto::Error> {
        Ok([0x80; 16])
    }
}

#[test]
fn a_save_name_may_hold_dots_but_not_be_a_dot_name() {
    // Silent Hill: Shattered Memories keeps its saves under STORE.000.
    let f = Fixture::new();
    let mut fs = f.filesystem();
    let mut m = params(1, 1536);
    m.load(PARAM + 76, b"STORE.000\0").unwrap();
    assert_eq!(run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap(), 0);
    assert_eq!(result(&m), 0);
    let saved = f.stick.join("PSP/SAVEDATA/TEST99901STORE.000/DATA.BIN");
    assert_eq!(fs::read(saved).unwrap(), b"first");
    for bad in [b".\0".as_slice(), b"..\0"] {
        let mut m = params(1, 1536);
        m.load(PARAM + 76, bad).unwrap();
        assert_eq!(invoke(&mut Savedata::local_plain(), Some(&mut fs), &mut m, INIT, PARAM, 0).unwrap(), 0x80110004);
    }
}

/// A FILES request's list (three lists of up to four entries each, at LIST + 0x40 on): its counts and
/// each listed (name, size).
fn files_request(m: &mut Memory) {
    const LIST: u32 = DATA + 0x400;
    m.write_u32(PARAM + 48, 12).unwrap();
    m.write_u32(PARAM + 1528, LIST).unwrap();
    m.fill(LIST, 36 + 3 * 4 * 80, 0xee).unwrap();
    for group in 0..3u32 {
        m.write_u32(LIST + group * 4, 4).unwrap();
        m.write_u32(LIST + 24 + group * 4, LIST + 0x40 + group * 4 * 80).unwrap();
    }
}
fn listed(m: &Memory) -> Vec<Vec<(String, u64)>> {
    const LIST: u32 = DATA + 0x400;
    (0..3u32)
        .map(|group| {
            let count = m.read_u32(LIST + 12 + group * 4).unwrap();
            (0..count)
                .map(|n| {
                    let at = LIST + 0x40 + (group * 4 + n) * 80;
                    assert_eq!(m.read_u32(at).unwrap(), 0x21ff);
                    let size = u64::from(m.read_u32(at + 8).unwrap()) | u64::from(m.read_u32(at + 12).unwrap()) << 32;
                    let name = m.read(at + 64, 16).unwrap();
                    let name = String::from_utf8(name.iter().copied().take_while(|&b| b != 0).collect()).unwrap();
                    (name, size)
                })
                .collect()
        })
        .collect()
}

#[test]
fn files_lists_a_saves_normal_and_system_files_and_a_missing_save_is_no_data() {
    let f = Fixture::new();
    let mut fs = seed(&f);
    let mut m = params(12, 1536);
    files_request(&mut m);
    assert_eq!(run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap(), 0);
    assert_eq!(result(&m), 0);
    let sfo = fs::metadata(f.file("PARAM.SFO")).unwrap().len();
    assert_eq!(listed(&m), [vec![], vec![("DATA.BIN".into(), 5)], vec![("PARAM.SFO".into(), sfo)]]);
    assert_eq!(m.read_u32(PARAM + 52).unwrap(), 1021);
    let mut m = params(12, 1536);
    files_request(&mut m);
    m.load(PARAM + 76, b"NONE\0").unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x80110327);
    let mut m = params(12, 1536);
    files_request(&mut m);
    m.write_u32(DATA + 0x400 + 4, 8193).unwrap();
    run(&mut Savedata::local_plain(), &mut fs, &mut m).unwrap();
    assert_eq!(result(&m), 0x80110328, "too many normal entries asked");
}
