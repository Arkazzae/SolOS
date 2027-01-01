use psp::host::storage_fs;

use psp::io::{FileSystem, INVALID, Io, NOT_FOUND, READ_ONLY, normalize_path};
use psp::{Cpu, Import, Memory};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};
use storage_fs::{GameFs, MEMORY_STICK_CAPACITY};

struct Fixture {
    root: PathBuf,
    iso: PathBuf,
    stick: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static SEQUENCE: AtomicU32 = AtomicU32::new(0);
        let root = std::env::temp_dir().join(format!(
            "sol-psp-storage-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let iso = root.join("disc.iso");
        let stick = root.join("memory-stick");
        fs::write(&iso, image()).unwrap();
        Self { root, iso, stick }
    }
    fn open(&self) -> GameFs {
        GameFs::open(&self.iso, &self.stick).unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn both16(bytes: &mut [u8], value: u16) {
    bytes[..2].copy_from_slice(&value.to_le_bytes());
    bytes[2..4].copy_from_slice(&value.to_be_bytes());
}
fn both32(bytes: &mut [u8], value: u32) {
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.to_be_bytes());
}
fn record(name: &[u8], sector: u32, size: u32, directory: bool) -> Vec<u8> {
    let mut record = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    record[0] = record.len() as u8;
    both32(&mut record[2..10], sector);
    both32(&mut record[10..18], size);
    record[25] = if directory { 2 } else { 0 };
    both16(&mut record[28..32], 1);
    record[32] = name.len() as u8;
    record[33..33 + name.len()].copy_from_slice(name);
    record
}
fn image() -> Vec<u8> {
    let mut bytes = vec![0; 32 * 2048];
    let pvd = &mut bytes[16 * 2048..17 * 2048];
    pvd[..7].copy_from_slice(b"\x01CD001\x01");
    pvd[881] = 2;
    both32(&mut pvd[80..88], 32);
    both16(&mut pvd[120..124], 1);
    both16(&mut pvd[124..128], 1);
    both16(&mut pvd[128..132], 2048);
    pvd[156..190].copy_from_slice(&record(&[0], 20, 2048, true));
    bytes[17 * 2048..17 * 2048 + 7].copy_from_slice(b"\xffCD001\x01");
    let file = record(b"HELLO.TXT;1", 21, 10, false);
    bytes[20 * 2048..20 * 2048 + file.len()].copy_from_slice(&file);
    bytes[21 * 2048..21 * 2048 + 10].copy_from_slice(b"disc-asset");
    bytes
}

#[test]
fn game_storage_creates_savedata_directory_and_keeps_iso_read_only() {
    let fixture = Fixture::new();
    let original = fs::read(&fixture.iso).unwrap();
    let mut storage = fixture.open();
    assert!(storage.stat("ms0:/PSP/SAVEDATA").unwrap().is_directory);
    let mut data = [0; 10];
    assert_eq!(storage.read("disc0:/HELLO.TXT", 0, &mut data).unwrap(), 10);
    assert_eq!(&data, b"disc-asset");
    assert_eq!(
        storage.write("disc0:/HELLO.TXT", 0, b"changed"),
        Err(READ_ONLY)
    );
    assert_eq!(storage.truncate("umd0:/HELLO.TXT", 0), Err(READ_ONLY));
    assert_eq!(storage.remove("disc0:/HELLO.TXT"), Err(READ_ONLY));
    assert_eq!(storage.rename("ms0:/PSP", "disc0:/PSP"), Err(READ_ONLY));
    assert_eq!(fs::read(&fixture.iso).unwrap(), original);
    assert!(storage.is_read_only("disc0:/"));
    assert!(!storage.is_read_only("ms0:/"));
}

#[test]
fn saves_are_real_persistent_files_and_sparse_writes_have_zero_filled_holes() {
    let fixture = Fixture::new();
    let mut storage = fixture.open();
    let path = "ms0:/PSP/SAVEDATA/save.bin";
    storage.truncate(path, 0).unwrap();
    assert_eq!(storage.write(path, 3, b"save").unwrap(), 4);
    let mut bytes = [0xcc; 12];
    assert_eq!(storage.read(path, 0, &mut bytes).unwrap(), 7);
    assert_eq!(&bytes[..7], b"\0\0\0save");
    assert_eq!(
        storage.free_space("ms0:/").unwrap(),
        (MEMORY_STICK_CAPACITY - 7, MEMORY_STICK_CAPACITY)
    );
    storage.sync("ms0:/").unwrap();
    drop(storage);
    assert_eq!(
        fs::read(fixture.stick.join("PSP/SAVEDATA/save.bin")).unwrap(),
        b"\0\0\0save"
    );
    let mut reopened = fixture.open();
    assert_eq!(
        reopened.stat("fatms0:/psp/savedata/SAVE.BIN").unwrap().size,
        7
    );
    reopened.truncate(path, 3).unwrap();
    assert_eq!(
        reopened.free_space("ms0:/").unwrap().0,
        MEMORY_STICK_CAPACITY - 3
    );
}

#[test]
fn virtual_capacity_is_enforced_on_growth_and_reconstructed_on_reopen() {
    let fixture = Fixture::new();
    let path = "ms0:/large.bin";
    let mut storage = fixture.open();
    storage.truncate(path, MEMORY_STICK_CAPACITY).unwrap(); // Sparse host file.
    assert_eq!(storage.free_space("ms0:/").unwrap().0, 0);
    assert_eq!(
        storage.write(path, MEMORY_STICK_CAPACITY, b"x"),
        Err(0x8001_001c)
    );
    assert_eq!(
        storage.truncate(path, MEMORY_STICK_CAPACITY + 1),
        Err(0x8001_001c)
    );
    assert_eq!(storage.stat(path).unwrap().size, MEMORY_STICK_CAPACITY);
    drop(storage);
    let mut reopened = fixture.open();
    assert_eq!(reopened.free_space("ms0:/").unwrap().0, 0);
    reopened.truncate(path, 100).unwrap();
    assert_eq!(
        reopened.free_space("ms0:/").unwrap().0,
        MEMORY_STICK_CAPACITY - 100
    );
    reopened.remove(path).unwrap();
    assert_eq!(
        reopened.free_space("ms0:/").unwrap().0,
        MEMORY_STICK_CAPACITY
    );
}

#[test]
fn directory_and_rename_operations_preserve_contents_and_capacity_accounting() {
    let fixture = Fixture::new();
    let mut storage = fixture.open();
    storage.create_dir("ms0:/PSP/SAVEDATA/game", 0o777).unwrap();
    storage.truncate("ms0:/PSP/SAVEDATA/game/a.bin", 5).unwrap();
    storage
        .write("ms0:/PSP/SAVEDATA/game/a.bin", 0, b"hello")
        .unwrap();
    storage
        .rename(
            "ms0:/PSP/SAVEDATA/game/a.bin",
            "ms0:/PSP/SAVEDATA/game/b.bin",
        )
        .unwrap();
    storage
        .rename("ms0:/PSP/SAVEDATA/game", "ms0:/PSP/SAVEDATA/moved")
        .unwrap();
    storage.sync("ms0:/").unwrap();
    assert_eq!(
        storage.free_space("ms0:/").unwrap().0,
        MEMORY_STICK_CAPACITY - 5
    );
    assert_eq!(
        storage.list("ms0:/PSP/SAVEDATA/moved").unwrap()[0].name,
        "b.bin"
    );
    assert_eq!(
        storage.remove_dir("ms0:/PSP/SAVEDATA/moved"),
        Err(0x8001_005a)
    );
    assert_eq!(
        storage.rename(
            "ms0:/PSP/SAVEDATA/moved/b.bin",
            "ms0:/PSP/SAVEDATA/moved/b.bin"
        ),
        Err(0x8001_0011)
    );
    storage.remove("ms0:/PSP/SAVEDATA/moved/b.bin").unwrap();
    storage.remove_dir("ms0:/PSP/SAVEDATA/moved").unwrap();
    assert_eq!(
        storage.free_space("ms0:/").unwrap().0,
        MEMORY_STICK_CAPACITY
    );
    assert_eq!(storage.remove_dir("ms0:/"), Err(0x8001_000d));
}

#[cfg(unix)]
#[test]
fn guest_paths_cannot_follow_symlinks_or_hardlinks_outside_the_storage_root() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    let mut storage = fixture.open();
    let outside = fixture.root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("secret"), b"untouched").unwrap();
    symlink(&outside, fixture.stick.join("escape")).unwrap();
    assert_eq!(
        storage.read("ms0:/escape/secret", 0, &mut [0; 9]),
        Err(0x8001_000d)
    );
    assert_eq!(storage.truncate("ms0:/escape/new", 1), Err(0x8001_000d));
    assert_eq!(
        storage.create_dir("ms0:/escape/newdir", 0o777),
        Err(0x8001_000d)
    );
    assert_eq!(storage.stat("ms0:/../outside/secret"), Err(INVALID));
    fs::hard_link(outside.join("secret"), fixture.stick.join("linked")).unwrap();
    assert_eq!(
        storage.write("ms0:/linked", 0, b"changed"),
        Err(0x8001_000d)
    );
    assert_eq!(fs::read(outside.join("secret")).unwrap(), b"untouched");
    assert!(!outside.join("new").exists());
    assert!(!outside.join("newdir").exists());
}

#[test]
fn current_memory_stick_device_is_preserved_when_normalizing_relative_paths() {
    assert_eq!(
        normalize_path("ms0:/PSP/SAVEDATA", "game/save.bin").unwrap(),
        "ms0:/PSP/SAVEDATA/game/save.bin"
    );
    assert_eq!(
        normalize_path("ms0:/PSP/SAVEDATA", "/PSP").unwrap(),
        "ms0:/PSP"
    );
    assert_eq!(
        normalize_path("disc0:/PSP_GAME", "fatms0:/PSP/SAVEDATA").unwrap(),
        "ms0:/PSP/SAVEDATA"
    );
    assert_eq!(normalize_path("ms0:/", "../outside"), Err(INVALID));
    assert_eq!(
        normalize_path("disc0:/PSP_GAME", "ms0:PSP/SAVEDATA/ULUS10509").unwrap(),
        "ms0:/PSP/SAVEDATA/ULUS10509",
        "a device path without its first slash is from the root"
    );
    assert_eq!(normalize_path("disc0:/", "ms0:../x"), Err(INVALID));
}

const PATH: u32 = 0x0880_1000;
const DATA: u32 = 0x0880_2000;
const OUTPUT: u32 = 0x0880_3000;
#[test]
fn case_aliases_share_current_append_eof_and_truncation_size() {
    let fixture = Fixture::new();
    let mut io = Io::new();
    io.attach(Box::new(fixture.open()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, b"ms0:/PSP/SAVEDATA/file.dat\0").unwrap();
    let first = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x303, 0],
    );
    memory.load(PATH, b"ms0:/psp/savedata/FILE.DAT\0").unwrap();
    let second = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x103, 0],
    );
    memory.load(DATA, b"BBBB").unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x42ec_03ac,
            &[second, DATA, 4]
        ),
        4
    );
    memory.load(DATA, b"A").unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x42ec_03ac,
            &[first, DATA, 1]
        ),
        1
    );
    assert_eq!(
        fs::read(fixture.stick.join("PSP/SAVEDATA/file.dat")).unwrap(),
        b"BBBBA"
    );
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x403, 0],
    );
    call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[second, 0, 0]);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x6a63_8d83,
            &[second, OUTPUT, 8]
        ),
        0
    );
    memory.load(DATA, b"Z").unwrap();
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x42ec_03ac,
        &[first, DATA, 1],
    );
    assert_eq!(
        fs::read(fixture.stick.join("PSP/SAVEDATA/file.dat")).unwrap(),
        b"Z"
    );
}

#[test]
fn rename_preserves_open_file_ids_and_child_ids_when_old_names_are_recreated() {
    for directory in [false, true] {
        let fixture = Fixture::new();
        let mut storage = fixture.open();
        if directory {
            storage.create_dir("ms0:/PSP/SAVEDATA/game", 0o777).unwrap();
        }
        let mut io = Io::new();
        io.attach(Box::new(storage));
        if directory {
            io.chdir("ms0:/PSP/SAVEDATA/game").unwrap();
        }
        let mut cpu = Cpu::new(0x0880_4000);
        let mut memory = Memory::new();
        let (original, source, destination, moved, local_original, local_moved) = if directory {
            (
                "ms0:/PSP/SAVEDATA/game/file.dat",
                "ms0:/psp/savedata/GAME",
                "ms0:/PSP/SAVEDATA/moved",
                "ms0:/PSP/SAVEDATA/moved/file.dat",
                "PSP/SAVEDATA/game/file.dat",
                "PSP/SAVEDATA/moved/file.dat",
            )
        } else {
            (
                "ms0:/PSP/SAVEDATA/a.dat",
                "ms0:/psp/savedata/A.DAT",
                "ms0:/PSP/SAVEDATA/b.dat",
                "ms0:/PSP/SAVEDATA/b.dat",
                "PSP/SAVEDATA/a.dat",
                "PSP/SAVEDATA/b.dat",
            )
        };
        memory
            .load(PATH, format!("{original}\0").as_bytes())
            .unwrap();
        let old = call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x109f_50bc,
            &[PATH, 0x203, 0],
        );
        memory.load(DATA, b"old").unwrap();
        call(&mut io, &mut cpu, &mut memory, 0x42ec_03ac, &[old, DATA, 3]);
        memory.load(PATH, format!("{source}\0").as_bytes()).unwrap();
        memory
            .load(DATA, format!("{destination}\0").as_bytes())
            .unwrap();
        assert_eq!(
            call(&mut io, &mut cpu, &mut memory, 0x7791_03a0, &[PATH, DATA]),
            0
        );
        if directory {
            assert_eq!(io.current_directory(), destination);
            memory.load(PATH, b"ms0:/PSP/SAVEDATA/game\0").unwrap();
            assert_eq!(
                call(&mut io, &mut cpu, &mut memory, 0x06a7_0004, &[PATH, 0o777]),
                0
            );
        }
        memory
            .load(PATH, format!("{original}\0").as_bytes())
            .unwrap();
        let new = call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x109f_50bc,
            &[PATH, 0x203, 0],
        );
        memory.load(DATA, b"new").unwrap();
        call(&mut io, &mut cpu, &mut memory, 0x42ec_03ac, &[new, DATA, 3]);
        memory.load(DATA, b"!").unwrap();
        assert_eq!(
            call(&mut io, &mut cpu, &mut memory, 0x42ec_03ac, &[old, DATA, 1]),
            1
        );
        assert_eq!(
            fs::read(fixture.stick.join(local_original)).unwrap(),
            b"new"
        );
        assert_eq!(fs::read(fixture.stick.join(local_moved)).unwrap(), b"old!");
        assert_eq!(io.read_file(moved, 100).unwrap(), b"old!");
    }
}
fn call(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "IoFileMgrForUser".into(),
        nid,
        stub: 0x0880_4000,
    };
    assert!(Io::supports(&import));
    io.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

#[test]
fn guest_file_ids_create_append_share_size_truncate_and_persist_data() {
    let fixture = Fixture::new();
    let mut io = Io::new();
    io.attach(Box::new(fixture.open()));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, b"ms0:/PSP/SAVEDATA\0").unwrap();
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x55f4_717d, &[PATH]),
        0
    );
    assert_eq!(io.current_directory(), "ms0:/PSP/SAVEDATA");
    memory.load(PATH, b"test.dat\0").unwrap();
    let first = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x303, 0o666],
    );
    assert!(first < 0x8000_0000);
    memory.load(DATA, b"data").unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x42ec_03ac,
            &[first, DATA, 4]
        ),
        4
    );
    let second = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x103, 0],
    );
    memory.load(DATA, b"!").unwrap();
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x42ec_03ac,
        &[second, DATA, 1],
    );
    memory.load(DATA, b"++").unwrap();
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x42ec_03ac,
        &[first, DATA, 2],
    );
    assert_eq!(
        fs::read(fixture.stick.join("PSP/SAVEDATA/test.dat")).unwrap(),
        b"data!++"
    );
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x109f_50bc,
            &[PATH, 0xa03, 0]
        ),
        0x8001_0011
    );
    let third = call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x403, 0],
    );
    memory.load(DATA, b"new").unwrap();
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x42ec_03ac,
        &[first, DATA, 3],
    );
    assert_eq!(
        call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[second, 0, 0]),
        0
    );
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x6a63_8d83,
            &[second, OUTPUT, 8]
        ),
        3
    );
    assert_eq!(memory.read(OUTPUT, 3).unwrap(), b"new");
    for fd in [first, second, third] {
        assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]), 0);
    }
    drop(io);
    let mut reopened = fixture.open();
    assert_eq!(reopened.stat("ms0:/PSP/SAVEDATA/test.dat").unwrap().size, 3);
}

#[test]
fn devctl_uses_attached_card_presence_callbacks_write_protection_and_real_space() {
    let fixture = Fixture::new();
    let mut storage = fixture.open();
    storage.truncate("ms0:/one-cluster.bin", 1).unwrap();
    let mut io = Io::new();
    io.attach(Box::new(storage));
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    memory.load(PATH, b"fatms0:\0").unwrap();
    memory.write_u32(DATA, 0x100).unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0241_5821, DATA, 4, 0, 0]
        ),
        0
    );
    assert_eq!(io.take_callback_notifications(), [(0x100, 1)]);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0242_5823, 0, 0, OUTPUT, 0]
        ),
        0
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 1);
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0242_5824, 0, 0, OUTPUT, 4]
        ),
        0
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 0);
    memory.write_u32(DATA, OUTPUT).unwrap();
    assert_eq!(
        call(
            &mut io,
            &mut cpu,
            &mut memory,
            0x54f5_fb11,
            &[PATH, 0x0242_5818, DATA, 4, 0, 0]
        ),
        0
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 65536);
    assert_eq!(memory.read_u32(OUTPUT + 4).unwrap(), 65535);
    assert_eq!(memory.read_u32(OUTPUT + 12).unwrap(), 512);
    assert_eq!(memory.read_u32(OUTPUT + 16).unwrap(), 64);
    memory.write_u32(DATA, 0).unwrap();
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x54f5_fb11,
        &[PATH, 0x0241_5823, DATA, 4, 0, 0],
    );
    call(
        &mut io,
        &mut cpu,
        &mut memory,
        0x54f5_fb11,
        &[PATH, 0x0242_5823, 0, 0, OUTPUT, 4],
    );
    assert_eq!(memory.read_u32(OUTPUT).unwrap(), 0);
    assert_eq!(io.read_file("ms0:/missing.bin", 100), Err(NOT_FOUND));
}

#[test]
fn browser_stick_keeps_the_console_identity_and_commits_a_save_together() {
    use psp::host::{disc_fs::DiscFs, memory_stick::{Stick, Storage}};
    use psp::io::FileWrite;
    let stick = Stick::default();
    let disc = DiscFs::from_reader(std::io::Cursor::new(image())).unwrap();
    let mut storage = Storage { disc, stick: stick.clone() };
    let dir = "ms0:/PSP/SAVEDATA/GAME";
    let file = "ms0:/psp/savedata/game/score";
    let score = |value| FileWrite { name: "SCORE".into(), bytes: vec![value] };
    storage.replace_files(dir, &[score(7)]).unwrap();
    let backup = stick.save([3; 16]);
    let invalid = FileWrite { name: "../outside".into(), bytes: vec![] };
    assert!(storage.replace_files(dir, &[score(9), invalid]).is_err());
    assert_eq!(stick.save([3; 16]), backup);
    storage.write(file, 0, &[8]).unwrap();
    assert!(stick.load(&backup[1..]).is_err());
    let mut data = [0];
    storage.read(file, 0, &mut data).unwrap();
    assert_eq!(data, [8]);
    assert_eq!(stick.load(&backup).unwrap(), [3; 16]);
    storage.read(file, 0, &mut data).unwrap();
    assert_eq!(data, [7]);
    assert!(storage.truncate(file, u64::MAX).is_err());
    assert!(storage.write("disc0:/HELLO.TXT", 0, &[2]).is_err());
    assert_eq!(storage.list(dir).unwrap().len(), 1);
}
