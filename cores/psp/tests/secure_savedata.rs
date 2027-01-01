use psp::host::storage_fs;
use psp::{
    Cpu, Import, Memory,
    io::{FileSystem, FileWrite, Io},
    savedata::{CryptoContext, Savedata, SavedataError},
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
const PARAM: u32 = 0x0880_1000;
const DATA: u32 = 0x0880_4000;
const ICON: u32 = 0x0881_0000;
const INIT: u32 = 0x50c4_cd57;
const UPDATE: u32 = 0xd4b9_5ffb;
const STATUS: u32 = 0x8874_dbe0;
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
use psp::host::console_crypto_host;
#[derive(Debug)]
struct SyntheticHost {
    nonce: u8,
    key: [u8; 16],
    fail: bool,
}
impl psp::console_crypto::Host for SyntheticHost {
    fn fill_random(&mut self, out: &mut [u8]) -> Result<(), psp::console_crypto::Error> {
        for (i, b) in out.iter_mut().enumerate() {
            *b = self.nonce.wrapping_add(i as u8);
        }
        if self.fail {
            return Err(psp::console_crypto::Error::Backend(
                "injected entropy failure".into(),
            ));
        }
        self.nonce = self.nonce.wrapping_add(1);
        Ok(())
    }
    fn per_console_key(&mut self) -> Result<[u8; 16], psp::console_crypto::Error> {
        Ok(self.key)
    }
}
fn console() -> psp::console_crypto::ConsoleCrypto {
    let mut c = psp::console_crypto::ConsoleCrypto::default();
    c.attach(Box::new(SyntheticHost {
        nonce: 0x40,
        key: std::array::from_fn(|i| 0x80 + i as u8),
        fail: false,
    }));
    c
}
fn call(
    s: &mut Savedata,
    io: &mut Io,
    console: &mut psp::console_crypto::ConsoleCrypto,
    m: &mut Memory,
    sdk: u32,
    nid: u32,
    now: u64,
) -> Result<u32, SavedataError> {
    let mut cpu = Cpu::new(0);
    cpu.r[4] = PARAM;
    s.invoke_with_console(
        &Import {
            library: "sceUtility".into(),
            nid,
            stub: 0,
        },
        &cpu,
        m,
        io,
        CryptoContext { console, sdk },
        now,
    )
}
fn run(
    io: &mut Io,
    console: &mut psp::console_crypto::ConsoleCrypto,
    m: &mut Memory,
    sdk: u32,
) -> Result<Savedata, SavedataError> {
    let mut s = Savedata::new();
    assert_eq!(call(&mut s, io, console, m, sdk, INIT, 0)?, 0);
    assert_eq!(call(&mut s, io, console, m, sdk, STATUS, 200000)?, 2);
    assert_eq!(call(&mut s, io, console, m, sdk, UPDATE, 200000)?, 0);
    Ok(s)
}
fn setup(f: &Fixture) -> Io {
    let mut io = Io::new();
    io.attach(Box::new(f.filesystem()));
    io
}
fn gamekey() -> [u8; 16] {
    std::array::from_fn(|i| (i * 3 + 1) as u8)
}
fn secure_params(mode: u32, size: u32, version: u32) -> Memory {
    let mut m = params(mode, size);
    if size == 1536 {
        m.load(PARAM + 1500, &gamekey()).unwrap();
        m.write_u32(PARAM + 1516, version).unwrap();
    }
    m
}
fn result(m: &Memory) -> u32 {
    m.read_u32(PARAM + 28).unwrap()
}
fn profile(size: u32, sdk: u32, version: u32) -> psp::savedata::secure::Profile {
    psp::savedata::secure::Profile::select(size, sdk, version, gamekey()).unwrap()
}

#[test]
fn native_load_skips_all_null_optional_media_buffers_with_retained_capacities() {
    // Real Patapon2 autoload supplies ICON0.buf=NULL, bufSize=0x40000.
    // SDK savedata/utility loads with optional media buffers absent too.
    // The same contract applies to each media descriptor, without skipping
    // native SFO/data authentication or the requested main payload copy.
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    let mut save = secure_params(1, 1536, 0);
    let media = [
        ("ICON0.PNG", 1412),
        ("ICON1.PMF", 1428),
        ("PIC1.PNG", 1444),
        ("SND0.AT3", 1460),
    ];
    for (i, (_, offset)) in media.iter().enumerate() {
        let address = ICON + i as u32 * 4096;
        let bytes = vec![0x40 + i as u8; i + 5];
        save.load(address, &bytes).unwrap();
        save.write_u32(PARAM + offset, address).unwrap();
        save.write_u32(PARAM + offset + 4, 32).unwrap();
        save.write_u32(PARAM + offset + 8, bytes.len() as u32)
            .unwrap();
    }
    run(&mut io, &mut host, &mut save, 0x03010110).unwrap();
    assert_eq!(result(&save), 0);
    let before: Vec<_> = media
        .iter()
        .map(|(name, _)| fs::read(f.file(name)).unwrap())
        .collect();
    let mut load = secure_params(0, 1536, 0);
    load.fill(DATA, 256, 0xa5).unwrap();
    load.write_u32(PARAM + 124, 0).unwrap();
    for (_, offset) in &media {
        load.write_u32(PARAM + offset, 0).unwrap();
        load.write_u32(PARAM + offset + 4, 0x40000).unwrap();
    }
    let mut missing = psp::console_crypto::ConsoleCrypto::default();
    let s = run(&mut io, &mut missing, &mut load, 0x03010110).unwrap();
    assert_eq!(result(&load), 0);
    assert_eq!(s.last_error, None);
    assert_eq!(load.read(DATA, 5).unwrap(), b"first");
    assert_eq!(load.read(DATA + 5, 251).unwrap(), [0xa5; 251]);
    assert_eq!(load.read_u32(PARAM + 124).unwrap(), 5);
    for (i, (name, offset)) in media.iter().enumerate() {
        assert_eq!(load.read_u32(PARAM + offset + 8).unwrap(), (i + 5) as u32);
        assert_eq!(fs::read(f.file(name)).unwrap(), before[i]);
    }
}

#[test]
fn invalid_nonnull_optional_media_still_rejects_atomically_for_each_descriptor() {
    let media = [
        ("ICON0.PNG", 1412),
        ("ICON1.PMF", 1428),
        ("PIC1.PNG", 1444),
        ("SND0.AT3", 1460),
    ];
    for (_, invalid_offset) in media {
        let f = Fixture::new();
        let mut io = setup(&f);
        let mut host = console();
        let mut save = secure_params(1, 1536, 0);
        for (name, _) in media {
            fs::create_dir_all(f.file(name).parent().unwrap()).unwrap();
            fs::write(f.file(name), b"media").unwrap();
        }
        run(&mut io, &mut host, &mut save, 0x03010110).unwrap();
        assert_eq!(result(&save), 0);
        let mut load = secure_params(0, 1536, 0);
        load.fill(DATA, 256, 0xa5).unwrap();
        load.write_u32(PARAM + 124, 0).unwrap();
        for (_, offset) in media {
            load.write_u32(PARAM + offset, 0).unwrap();
            load.write_u32(PARAM + offset + 4, 0x40000).unwrap();
        }
        load.write_u32(PARAM + invalid_offset, 0x7fff_fff0).unwrap();
        load.write_u32(PARAM + invalid_offset + 4, 32).unwrap();
        run(&mut io, &mut host, &mut load, 0x03010110).unwrap();
        assert_eq!(result(&load), 0x80110308);
        assert_eq!(load.read(DATA, 256).unwrap(), [0xa5; 256]);
        assert_eq!(load.read_u32(PARAM + 124).unwrap(), 0);
    }
}

#[test]
fn null_optional_media_on_save_preserves_files_but_null_main_data_remains_invalid() {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    let media = [
        ("ICON0.PNG", 1412),
        ("ICON1.PMF", 1428),
        ("PIC1.PNG", 1444),
        ("SND0.AT3", 1460),
    ];
    let mut save = secure_params(1, 1536, 0);
    run(&mut io, &mut host, &mut save, 0x03010110).unwrap();
    for (name, _) in media {
        fs::write(f.file(name), b"preserved media").unwrap();
    }
    save = secure_params(1, 1536, 0);
    save.load(DATA, b"other").unwrap();
    for (_, offset) in media {
        save.write_u32(PARAM + offset, 0).unwrap();
        save.write_u32(PARAM + offset + 4, 0x40000).unwrap();
        save.write_u32(PARAM + offset + 8, 0).unwrap();
    }
    run(&mut io, &mut host, &mut save, 0x03010110).unwrap();
    assert_eq!(result(&save), 0);
    let data_before = fs::read(f.file("DATA.BIN")).unwrap();
    let sfo_before = fs::read(f.file("PARAM.SFO")).unwrap();
    for (name, _) in media {
        assert_eq!(fs::read(f.file(name)).unwrap(), b"preserved media");
    }
    for (mode, error) in [(0, 0x80110308), (1, 0x80110388)] {
        let mut m = secure_params(mode, 1536, 0);
        m.write_u32(PARAM + 116, 0).unwrap();
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        assert_eq!(result(&m), error);
        assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), data_before);
        assert_eq!(fs::read(f.file("PARAM.SFO")).unwrap(), sfo_before);
    }
}
#[test]
fn firmware_save_modes_persist_authenticated_ciphertext_and_reload_without_a_console_backend() {
    for (size, sdk, version, mode) in [
        (1480, 0x01050010, 0, 1),
        (1500, 0x02060010, 0, 1),
        (1536, 0x02060010, 0, 3),
        (1536, 0x03010110, 0, 5),
        (1536, 0x03010110, 1, 1),
        (1536, 0x03010110, 2, 3),
    ] {
        let f = Fixture::new();
        let mut io = setup(&f);
        let mut host = console();
        let mut m = secure_params(1, size, version);
        run(&mut io, &mut host, &mut m, sdk).unwrap();
        assert_eq!(result(&m), 0);
        let cipher = fs::read(f.file("DATA.BIN")).unwrap();
        assert_eq!(cipher.len(), 21);
        assert_ne!(&cipher[16..], b"first");
        let sfo = fs::read(f.file("PARAM.SFO")).unwrap();
        psp::savedata::secure::verify_sfo(&sfo, mode, None).unwrap();
        let hash = psp::savedata::secure::sfo_file_hash(&sfo, "DATA.BIN").unwrap();
        assert_eq!(
            psp::savedata::secure::decrypt(profile(size, sdk, version), &cipher, &hash).unwrap(),
            b"first"
        );
        drop(io);
        let mut io = setup(&f);
        let mut missing = psp::console_crypto::ConsoleCrypto::default();
        let mut m = secure_params(0, size, version);
        m.fill(DATA, 256, 0xa5).unwrap();
        run(&mut io, &mut missing, &mut m, sdk).unwrap();
        assert_eq!(result(&m), 0);
        assert_eq!(m.read(DATA, 5).unwrap(), b"first");
        assert_eq!(m.read_u32(PARAM + 124).unwrap(), 5);
        assert_eq!(m.read(DATA + 5, 251).unwrap(), [0xa5; 251]);
    }
}
#[test]
fn loads_independent_primary_c_oracle_files_and_sfos_for_each_native_mode() {
    for (mode, version, sfo, data) in [
        (
            1,
            1,
            include_bytes!("../src/savedata/fixtures/interop-sfo-mode1.bin").as_slice(),
            include_bytes!("../src/savedata/fixtures/data-mode1.bin").as_slice(),
        ),
        (
            3,
            2,
            include_bytes!("../src/savedata/fixtures/interop-sfo-mode3.bin").as_slice(),
            include_bytes!("../src/savedata/fixtures/data-mode3.bin").as_slice(),
        ),
        (
            5,
            0,
            include_bytes!("../src/savedata/fixtures/interop-sfo-mode5.bin").as_slice(),
            include_bytes!("../src/savedata/fixtures/data-mode5.bin").as_slice(),
        ),
    ] {
        let f = Fixture::new();
        let mut fs = f.filesystem();
        fs.replace_files(
            SLOT,
            &[
                FileWrite {
                    name: "PARAM.SFO".into(),
                    bytes: sfo.to_vec(),
                },
                FileWrite {
                    name: "DATA.BIN".into(),
                    bytes: data.to_vec(),
                },
            ],
        )
        .unwrap();
        drop(fs);
        let mut io = setup(&f);
        let mut host = psp::console_crypto::ConsoleCrypto::default();
        let mut m = secure_params(0, 1536, version);
        m.fill(DATA, 256, 0xa5).unwrap();
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        assert_eq!(result(&m), 0, "mode {mode}");
        assert_eq!(
            m.read(DATA, 31).unwrap(),
            (0..31).map(|i| (i * 13 + 7) as u8).collect::<Vec<_>>()
        );
        assert_eq!(m.read(PARAM + 128, 19).unwrap(), b"Synthetic Savedata\0");
        assert_eq!(m.read_u32(PARAM + 52).unwrap(), 1021);
    }
}
#[test]
fn save_without_entropy_or_with_failed_entropy_keeps_memory_and_existing_files_unchanged() {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut good = console();
    let mut m = secure_params(1, 1536, 0);
    run(&mut io, &mut good, &mut m, 0x03010110).unwrap();
    let before = fs::read(f.file("DATA.BIN")).unwrap();
    let old_sfo = fs::read(f.file("PARAM.SFO")).unwrap();
    for fail in [false, true] {
        let mut host = psp::console_crypto::ConsoleCrypto::default();
        if fail {
            host.attach(Box::new(SyntheticHost {
                nonce: 1,
                key: [7; 16],
                fail: true,
            }));
        }
        let mut m = secure_params(1, 1536, 0);
        m.load(DATA, b"other").unwrap();
        let memory = m.read_copy(PARAM, 1536).unwrap();
        let error = run(&mut io, &mut host, &mut m, 0x03010110).unwrap_err();
        assert!(matches!(error, SavedataError::CryptoHost(_)));
        assert_eq!(m.read_copy(PARAM, 1536).unwrap(), memory);
        assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), before);
        assert_eq!(fs::read(f.file("PARAM.SFO")).unwrap(), old_sfo);
    }
    let mut host = psp::console_crypto::ConsoleCrypto::default();
    host.attach(Box::new(SyntheticHost {
        nonce: 1,
        key: [7; 16],
        fail: true,
    }));
    let mut bytes = [0xa5; 12];
    assert!(host.fill_random(&mut bytes).is_err());
    assert_eq!(bytes, [0xa5; 12]);
}
#[test]
fn data_sfo_wrong_key_and_wrong_profile_fail_before_guest_payload_mutation() {
    for fault in 0..6 {
        let f = Fixture::new();
        let mut io = setup(&f);
        let mut host = console();
        let mut m = secure_params(1, 1536, 0);
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        let mut load = secure_params(0, 1536, 0);
        load.fill(DATA, 256, 0xa5).unwrap();
        load.fill(ICON, 32, 0xb6).unwrap();
        load.write_u32(PARAM + 1412, ICON).unwrap();
        load.write_u32(PARAM + 1416, 32).unwrap();
        match fault {
            0 | 1 => {
                let mut bytes = fs::read(f.file("DATA.BIN")).unwrap();
                let i = if fault == 0 { 0 } else { 20 };
                bytes[i] ^= 1;
                fs::write(f.file("DATA.BIN"), bytes).unwrap();
            }
            2 => {
                let mut bytes = fs::read(f.file("PARAM.SFO")).unwrap();
                let i = bytes.len() - 1;
                bytes[i] ^= 1;
                fs::write(f.file("PARAM.SFO"), bytes).unwrap();
            }
            3 => load.write_u8(PARAM + 1500, 0xff).unwrap(),
            4 => load.write_u32(PARAM + 1516, 2).unwrap(),
            5 => load.write_u32(PARAM + 120, 4).unwrap(),
            _ => unreachable!(),
        }
        run(&mut io, &mut host, &mut load, 0x03010110).unwrap();
        assert_eq!(result(&load), 0x80110306, "fault {fault}");
        assert_eq!(load.read(DATA, 256).unwrap(), [0xa5; 256]);
        assert_eq!(load.read(ICON, 32).unwrap(), [0xb6; 32]);
        assert_eq!(load.read_u32(PARAM + 124).unwrap(), 0);
    }
}
#[test]
fn version_and_key_validation_match_hardware_errors_with_no_filesystem_mutation() {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    for version in [4, 5, 6, u32::MAX] {
        let mut m = secure_params(1, 1536, version);
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        assert_eq!(result(&m), 0x80110388);
        assert!(!f.file("PARAM.SFO").exists());
    }
    for version in [0, 2, 3] {
        let mut m = secure_params(1, 1536, version);
        m.fill(PARAM + 1500, 16, 0).unwrap();
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        assert_eq!(result(&m), 0x80110388);
    }
    let mut m = secure_params(1, 1536, 1);
    m.fill(PARAM + 1500, 16, 0).unwrap();
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0);
    for version in [4, u32::MAX] {
        let mut m = secure_params(0, 1536, version);
        m.fill(DATA, 256, 0xa5).unwrap();
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        assert_eq!(result(&m), 0x80110308);
        assert_eq!(m.read(DATA, 256).unwrap(), [0xa5; 256]);
    }
}
#[test]
fn adding_a_second_secure_data_file_preserves_and_authenticates_the_first() {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    let mut m = secure_params(1, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    let first = fs::read(f.file("DATA.BIN")).unwrap();
    let mut m = secure_params(1, 1536, 0);
    m.load(PARAM + 100, b"NEXT.BIN\0").unwrap();
    m.load(DATA, b"other").unwrap();
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), first);
    let sfo = fs::read(f.file("PARAM.SFO")).unwrap();
    psp::savedata::secure::verify_sfo(&sfo, 5, None).unwrap();
    for name in ["DATA.BIN", "NEXT.BIN"] {
        psp::savedata::secure::sfo_file_hash(&sfo, name).unwrap();
    }
    let mut m = secure_params(0, 1536, 0);
    m.fill(DATA, 256, 0xa5).unwrap();
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!(m.read(DATA, 5).unwrap(), b"first");
}
#[test]
fn missing_files_need_no_crypto_backend_and_new_save_does_not_silently_overwrite_local_plain_format()
 {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut missing = psp::console_crypto::ConsoleCrypto::default();
    let mut m = secure_params(0, 1536, 0);
    run(&mut io, &mut missing, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0x80110307);
    let mut fs = f.filesystem();
    let mut m = params(1, 1480);
    let mut cpu = Cpu::new(0);
    cpu.r[4] = PARAM;
    let mut s = Savedata::local_plain();
    let import = |nid| Import {
        library: "sceUtility".into(),
        nid,
        stub: 0,
    };
    s.invoke(&import(INIT), &cpu, &mut m, Some(&mut fs), 0)
        .unwrap();
    s.invoke(&import(UPDATE), &cpu, &mut m, Some(&mut fs), 200000)
        .unwrap();
    drop(fs);
    let old = fs::read(f.file("DATA.BIN")).unwrap();
    let mut host = console();
    let mut m = secure_params(1, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0x80110385);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), old);
}
#[test]
fn os_entropy_identity_persists_outside_guest_storage_and_is_never_exposed_by_debug() {
    use psp::console_crypto::Host;
    let f = Fixture::new();
    let _fs = f.filesystem();
    let identity = f.root.join("console.key");
    let mut first = console_crypto_host::ConsoleCryptoHost::open(&f.stick, &identity).unwrap();
    let key = first.per_console_key().unwrap();
    let mut random = [0; 32];
    first.fill_random(&mut random).unwrap();
    drop(first);
    let mut second = console_crypto_host::ConsoleCryptoHost::open(&f.stick, &identity).unwrap();
    assert_eq!(second.per_console_key().unwrap(), key);
    assert_eq!(fs::read(&identity).unwrap(), key);
    let mut next = [0; 32];
    second.fill_random(&mut next).unwrap();
    assert_ne!(next, random);
    assert!(
        console_crypto_host::ConsoleCryptoHost::open(&f.stick, f.stick.join("bad.key")).is_err()
    );
    let malformed = f.root.join("malformed.key");
    fs::write(&malformed, [0; 15]).unwrap();
    assert!(console_crypto_host::ConsoleCryptoHost::open(&f.stick, &malformed).is_err());
    let debug = format!("{second:?}");
    assert!(!debug.contains(&format!("{key:?}")));
    assert!(!debug.contains(&format!("{key:02x?}")));
}
#[test]
fn every_native_rewrite_uses_fresh_nonce_and_empty_invalid_data_never_requests_crypto() {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    let mut m = secure_params(1, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    let first = fs::read(f.file("DATA.BIN")).unwrap();
    let mut m = secure_params(1, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    let second = fs::read(f.file("DATA.BIN")).unwrap();
    assert_ne!(&first[..16], &second[..16]);
    let mut missing = psp::console_crypto::ConsoleCrypto::default();
    let mut m = secure_params(1, 1536, 0);
    m.write_u32(PARAM + 124, 0).unwrap();
    run(&mut io, &mut missing, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0x80110388);
    assert_eq!(fs::read(f.file("DATA.BIN")).unwrap(), second);
}
#[test]
fn new_native_save_without_backend_fails_explicitly_without_creating_files_in_every_write_mode() {
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = psp::console_crypto::ConsoleCrypto::default();
    let mut m = secure_params(1, 1536, 0);
    assert!(matches!(
        run(&mut io, &mut host, &mut m, 0x03010110),
        Err(SavedataError::CryptoHost(
            psp::console_crypto::Error::Unavailable
        ))
    ));
    assert!(!f.file("PARAM.SFO").exists());
    for mode in [13, 17] {
        let mut m = secure_params(mode, 1536, 0);
        assert!(matches!(
            run(&mut io, &mut host, &mut m, 0x03010110),
            Err(SavedataError::CryptoHost(psp::console_crypto::Error::Unavailable))
        ));
        assert!(!f.file("PARAM.SFO").exists());
    }
    // Reading needs no backend: a save that is not there is RW_NO_DATA in the data modes.
    let mut m = secure_params(15, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0x80110327);
    let debug = format!("{:?}", console());
    assert_eq!(debug, "ConsoleCrypto { attached: true }");
}

#[cfg(unix)]
#[test]
fn host_identity_refuses_links_aliases_nonregular_and_wrong_sizes_without_changing_files() {
    use std::os::unix::fs::{MetadataExt, symlink};
    let f = Fixture::new();
    let _fs = f.filesystem();
    let valid = f.root.join("valid-console.key");
    let backend = console_crypto_host::ConsoleCryptoHost::open(&f.stick, &valid).unwrap();
    let original = fs::read(&valid).unwrap();
    assert_eq!(original.len(), 16);
    let debug = format!("{backend:?}");
    assert!(!debug.contains(&format!("{original:?}")));
    assert!(!debug.contains(&format!("{original:02x?}")));
    drop(backend);

    let link = f.root.join("symlink.key");
    symlink(&valid, &link).unwrap();
    assert!(console_crypto_host::ConsoleCryptoHost::open(&f.stick, &link).is_err());
    assert!(
        fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(fs::read(&valid).unwrap(), original);

    let alias = f.root.join("guest-alias");
    symlink(&f.stick, &alias).unwrap();
    let hidden = alias.join("forbidden-console.key");
    assert!(console_crypto_host::ConsoleCryptoHost::open(&f.stick, &hidden).is_err());
    assert!(!f.stick.join("forbidden-console.key").exists());

    let hard = f.root.join("hardlink.key");
    fs::hard_link(&valid, &hard).unwrap();
    assert_eq!(fs::metadata(&valid).unwrap().nlink(), 2);
    for path in [&valid, &hard] {
        assert!(console_crypto_host::ConsoleCryptoHost::open(&f.stick, path).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }
    for size in [0, 15, 17, 4097] {
        let path = f.root.join(format!("invalid-{size}.key"));
        let content = vec![0x63; size];
        fs::write(&path, &content).unwrap();
        assert!(console_crypto_host::ConsoleCryptoHost::open(&f.stick, &path).is_err());
        assert_eq!(fs::read(path).unwrap(), content);
    }
    let directory = f.root.join("directory.key");
    fs::create_dir(&directory).unwrap();
    assert!(console_crypto_host::ConsoleCryptoHost::open(&f.stick, &directory).is_err());
    assert!(directory.is_dir());
}

#[test]
fn the_secure_data_modes_make_write_and_read_one_file_of_a_save_at_a_time() {
    // MAKEDATASECURE, WRITEDATASECURE and READDATASECURE, as Silent Hill: Shattered Memories uses them.
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    let mut m = secure_params(15, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0x80110327, "nothing to read yet");
    let mut m = secure_params(13, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0);
    let mut m = secure_params(17, 1536, 0);
    m.load(PARAM + 100, b"NEXT.BIN\0").unwrap();
    m.load(DATA, b"other").unwrap();
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0);
    let sfo = fs::read(f.file("PARAM.SFO")).unwrap();
    psp::savedata::secure::verify_sfo(&sfo, 5, None).unwrap();
    for (name, expected) in [("DATA.BIN", b"first"), ("NEXT.BIN", b"other")] {
        psp::savedata::secure::sfo_file_hash(&sfo, name).unwrap();
        let mut m = secure_params(15, 1536, 0);
        m.load(PARAM + 100, format!("{name}\0").as_bytes()).unwrap();
        m.fill(DATA, 256, 0xa5).unwrap();
        run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
        assert_eq!(result(&m), 0, "{name}");
        assert_eq!(m.read(DATA, 5).unwrap(), expected);
    }
    let mut m = secure_params(15, 1536, 0);
    m.load(PARAM + 100, b"GONE.BIN\0").unwrap();
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0x80110309, "a file the save does not have");
}

#[test]
fn files_lists_a_secure_file_by_the_sfo_and_without_its_hash_bytes() {
    const LIST: u32 = DATA + 0x400;
    let f = Fixture::new();
    let mut io = setup(&f);
    let mut host = console();
    let mut m = secure_params(1, 1536, 0);
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    let stored = fs::metadata(f.file("DATA.BIN")).unwrap().len();
    let mut m = secure_params(12, 1536, 0);
    m.write_u32(PARAM + 1528, LIST).unwrap();
    m.fill(LIST, 36 + 3 * 80, 0).unwrap();
    for group in 0..3u32 {
        m.write_u32(LIST + group * 4, 1).unwrap();
        m.write_u32(LIST + 24 + group * 4, LIST + 0x40 + group * 80).unwrap();
    }
    run(&mut io, &mut host, &mut m, 0x03010110).unwrap();
    assert_eq!(result(&m), 0);
    assert_eq!([12, 16, 20].map(|o| m.read_u32(LIST + o).unwrap()), [1, 0, 1], "secure, normal, system");
    assert_eq!(m.read(LIST + 0x40 + 64, 9).unwrap(), b"DATA.BIN\0");
    assert_eq!(u64::from(m.read_u32(LIST + 0x40 + 8).unwrap()), stored - 16);
    assert_eq!(m.read(LIST + 0x40 + 160 + 64, 10).unwrap(), b"PARAM.SFO\0");
}
