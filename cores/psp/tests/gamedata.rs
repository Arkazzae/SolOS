use psp::io::{DirectoryEntry, FileInfo, FileSystem, NOT_FOUND};
use psp::kernel::Kernel;
use psp::{Cpu, Import, Memory};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

const PARAM: u32 = 0x0881_0000;
const INIT_START: u32 = 0x24ac_31eb;
const SHUTDOWN_START: u32 = 0x32e3_2dcb;
const UPDATE: u32 = 0x4aec_d179;
const GET_STATUS: u32 = 0xb57e_95d9;
const ABORT: u32 = 0x180f_7b62;

/// The disc's install files and the Memory Stick's, by path.
#[derive(Debug, Clone, Default)]
struct Files(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);
impl FileSystem for Files {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        let files = self.0.lock().unwrap();
        if let Some(bytes) = files.get(path) {
            return Ok(FileInfo { size: bytes.len() as u64, is_directory: false });
        }
        let prefix = format!("{path}/");
        if files.keys().any(|name| name.starts_with(&prefix)) {
            return Ok(FileInfo { size: 0, is_directory: true });
        }
        Err(NOT_FOUND)
    }
    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        let files = self.0.lock().unwrap();
        let bytes = files.get(path).ok_or(NOT_FOUND)?;
        let start = (offset as usize).min(bytes.len());
        let count = data.len().min(bytes.len() - start).min(1000);
        data[..count].copy_from_slice(&bytes[start..start + count]);
        Ok(count)
    }
    fn list(&mut self, path: &str) -> Result<Vec<DirectoryEntry>, u32> {
        let files = self.0.lock().unwrap();
        let prefix = format!("{path}/");
        let entries: Vec<_> = files
            .iter()
            .filter_map(|(name, bytes)| {
                let rest = name.strip_prefix(&prefix)?;
                (!rest.contains('/')).then(|| DirectoryEntry {
                    name: rest.to_string(),
                    info: FileInfo { size: bytes.len() as u64, is_directory: false },
                })
            })
            .collect();
        if entries.is_empty() { Err(NOT_FOUND) } else { Ok(entries) }
    }
    fn write(&mut self, path: &str, offset: u64, data: &[u8]) -> Result<usize, u32> {
        let mut files = self.0.lock().unwrap();
        let bytes = files.get_mut(path).ok_or(NOT_FOUND)?;
        let end = offset as usize + data.len();
        if bytes.len() < end {
            bytes.resize(end, 0);
        }
        bytes[offset as usize..end].copy_from_slice(data);
        Ok(data.len())
    }
    fn truncate(&mut self, path: &str, size: u64) -> Result<(), u32> {
        self.0.lock().unwrap().entry(path.to_string()).or_default().resize(size as usize, 0);
        Ok(())
    }
    /// A directory is there once a file is in it.
    fn create_dir(&mut self, _path: &str, _mode: u32) -> Result<(), u32> {
        Ok(())
    }
}

fn runtime(files: &Files) -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let mut kernel = Kernel::boot(&mut cpu, &mut memory, &[], 0).unwrap();
    kernel.io.attach(Box::new(files.clone()));
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..8].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: "sceUtility".into(), nid, stub: 0x0880_1000 };
    assert!(Kernel::supports(&import), "{nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

/// A request to install into ms0:/PSP/SAVEDATA/UCUS98751_INSTALL.
fn request(m: &mut Memory, size: u32, mode: u32) {
    m.load(PARAM, &vec![0; 1432]).unwrap();
    m.write_u32(PARAM, size).unwrap();
    m.write_u32(PARAM + 0x1c, 0xdead).unwrap();
    m.write_u32(PARAM + 0x30, mode).unwrap();
    m.load(PARAM + 0x34, b"UCUS98751\0").unwrap();
    m.load(PARAM + 0x44, b"_INSTALL\0").unwrap();
    m.load(PARAM + 0x58, b"Patapon 3\0").unwrap();
    m.load(PARAM + 0x58 + 128, b"Install data\0").unwrap();
}

fn disc() -> Files {
    let files = Files::default();
    let mut stored = files.0.lock().unwrap();
    stored.insert("disc0:/PSP_GAME/INSDIR/DATA0.BIN".into(), vec![1; 3000]);
    stored.insert("disc0:/PSP_GAME/INSDIR/DATA1.BIN".into(), vec![2; 1000]);
    drop(stored);
    files
}

#[test]
fn an_install_copies_the_discs_insdir_a_file_an_update_then_writes_its_param_sfo() {
    let files = disc();
    let (mut k, mut c, mut m) = runtime(&files);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 0x8011_0005, "no install yet");
    request(&mut m, 1432, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 1);
    assert_eq!(call(&mut k, &mut c, &mut m, UPDATE, &[1]), 0x8011_0001, "not running yet");
    k.clock_us += 200_000;
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 2);
    assert_eq!(call(&mut k, &mut c, &mut m, 0x2ad8_e239, &[0]), 0x8011_0001, "one utility dialog at a time");
    let mut progress = Vec::new();
    for _ in 0..3 {
        assert_eq!(call(&mut k, &mut c, &mut m, UPDATE, &[1]), 0);
        progress.push(m.read_u32(PARAM + 0x55c).unwrap());
    }
    assert_eq!(progress, [75, 100, 100], "DATA0.BIN, DATA1.BIN, then PARAM.SFO");
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 3);
    assert_eq!([0x1c, 0x560, 0x564].map(|o| m.read_u32(PARAM + o).unwrap()), [0, 2, 2]);
    let stored = files.0.lock().unwrap();
    let directory = "ms0:/PSP/SAVEDATA/UCUS98751_INSTALL";
    assert_eq!(stored[&format!("{directory}/DATA0.BIN")], vec![1; 3000]);
    assert_eq!(stored[&format!("{directory}/DATA1.BIN")], vec![2; 1000]);
    let sfo = &stored[&format!("{directory}/PARAM.SFO")];
    assert_eq!(&sfo[..4], b"\0PSF");
    assert!(sfo.windows(17).any(|w| w == b"UCUS98751_INSTALL"), "its directory");
    drop(stored);
    assert_eq!(call(&mut k, &mut c, &mut m, SHUTDOWN_START, &[]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 4);
    k.clock_us += 2_000;
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 0);
}

#[test]
fn a_bad_request_an_empty_insdir_a_bad_mode_and_an_abort_are_answered_as_the_psp_does() {
    let files = disc();
    let (mut k, mut c, mut m) = runtime(&files);
    request(&mut m, 1428, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM]), 0x8011_0004);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM + 2]), 0x8011_0002);
    request(&mut m, 1424, 0);
    m.load(PARAM + 0x44, b"../X\0").unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM]), 0x8011_0004, "not a save directory name");
    let (mut k2, mut c2, mut m2) = runtime(&Files::default());
    request(&mut m2, 1424, 0);
    assert_eq!(call(&mut k2, &mut c2, &mut m2, INIT_START, &[PARAM]), u32::MAX, "nothing to install");
    request(&mut m, 1424, 2);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM]), 0);
    k.clock_us += 200_000;
    assert_eq!(call(&mut k, &mut c, &mut m, UPDATE, &[1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 3);
    assert_eq!(m.read_u32(PARAM + 0x1c).unwrap(), 0x8011_1908, "INVALID_MODE");
    assert_eq!(call(&mut k, &mut c, &mut m, SHUTDOWN_START, &[]), 0);
    k.clock_us += 2_000;
    request(&mut m, 1424, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, ABORT, &[]), 0);
    assert_eq!(m.read_u32(PARAM + 0x1c).unwrap(), 1, "aborted");
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 4);
}

#[test]
fn a_file_larger_than_a_mebibyte_takes_an_update_for_each_mebibyte() {
    let files = Files::default();
    let big: Vec<u8> = (0..2_621_440u32).map(|n| (n % 251) as u8).collect();
    files.0.lock().unwrap().insert("disc0:/PSP_GAME/INSDIR/BIG.BIN".into(), big.clone());
    let (mut k, mut c, mut m) = runtime(&files);
    request(&mut m, 1432, 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAM]), 0);
    k.clock_us += 200_000;
    let mut progress = Vec::new();
    while call(&mut k, &mut c, &mut m, GET_STATUS, &[]) == 2 {
        assert_eq!(call(&mut k, &mut c, &mut m, UPDATE, &[1]), 0);
        progress.push(m.read_u32(PARAM + 0x55c).unwrap());
    }
    assert_eq!(progress, [40, 80, 100, 100], "1, 2 and 2.5 MiB of 2.5, then PARAM.SFO");
    assert!(files.0.lock().unwrap()["ms0:/PSP/SAVEDATA/UCUS98751_INSTALL/BIG.BIN"] == big);
}
