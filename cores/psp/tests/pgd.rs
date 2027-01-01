use psp::io::{FileInfo, FileSystem, Io, NOT_FOUND};
use psp::pgd::{Error, INVALID_HEADER, Pgd};
use psp::{Cpu, Import, Memory};
use std::collections::BTreeMap;

const KEY: [u8; 16] = *b"game licensee k1";
const PATH: u32 = 0x0880_1000;
const DATA: u32 = 0x0881_0000;
const BLOCK: u32 = 1024;

fn payload() -> Vec<u8> {
    (0..3000u32).map(|i| (i * 7 + i / 13) as u8).collect()
}

fn sealed() -> Vec<u8> {
    Pgd::seal(&payload(), &KEY, *b"header key 01234", *b"data key 0123456", BLOCK)
}

#[derive(Debug)]
struct Files(BTreeMap<String, Vec<u8>>);
impl FileSystem for Files {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        let file = self.0.get(path).ok_or(NOT_FOUND)?;
        Ok(FileInfo { size: file.len() as u64, is_directory: false })
    }
    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        let file = self.0.get(path).ok_or(NOT_FOUND)?;
        let start = (offset as usize).min(file.len());
        let n = data.len().min(file.len() - start);
        data[..n].copy_from_slice(&file[start..start + n]);
        Ok(n)
    }
}

fn io() -> (Io, Cpu, Memory) {
    let mut edata = b"\0PSPEDAT".to_vec();
    edata.resize(0x90, 0);
    edata.extend(sealed());
    let files = [
        ("disc0:/DATA.PGD".to_string(), sealed()),
        ("disc0:/PLAIN.BIN".to_string(), payload()),
        ("disc0:/DLC.EDAT".to_string(), edata),
    ];
    let mut io = Io::new();
    io.attach(Box::new(Files(files.into_iter().collect())));
    (io, Cpu::new(0x0880_4000), Memory::new())
}

fn call(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: "IoFileMgrForUser".into(), nid, stub: 0x0880_4000 };
    io.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

fn open(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, path: &str) -> u32 {
    memory.load(PATH, format!("{path}\0").as_bytes()).unwrap();
    // FGAMEDATA | read, as God of War: Ghost of Sparta opens its data.
    call(io, cpu, memory, 0x109f_50bc, &[PATH, 0x4000_0001, 0])
}

fn set_key(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, fd: u32, key: &[u8; 16]) -> u32 {
    memory.load(DATA - 0x100, key).unwrap();
    call(io, cpu, memory, 0x6363_2449, &[fd, 0x0410_0001, DATA - 0x100, 16, 0, 0])
}

fn read(io: &mut Io, cpu: &mut Cpu, memory: &mut Memory, fd: u32, size: u32) -> Vec<u8> {
    let count = call(io, cpu, memory, 0x6a63_8d83, &[fd, DATA, size]);
    memory.read_copy(DATA, count as usize).unwrap()
}

#[test]
fn a_sealed_header_opens_with_its_key_or_the_key_its_mac_gives_and_not_with_another() {
    let file = sealed();
    let header: &[u8; 0x90] = file[..0x90].try_into().unwrap();
    let pgd = Pgd::open(header, Some(&KEY)).unwrap();
    assert_eq!((pgd.data_size, pgd.block_size, pgd.data_offset), (3000, BLOCK, 0x90));
    assert_eq!(Pgd::open(header, None).unwrap(), pgd, "the inner MAC gives the version key");
    assert_eq!(Pgd::open(header, Some(b"another key 0123")), Err(Error::Invalid));
    for at in [0x20, 0x40, 0x75, 0x8f] {
        let mut tampered = *header;
        tampered[at] ^= 1;
        assert_eq!(Pgd::open(&tampered, Some(&KEY)), Err(Error::Invalid), "byte {at:#x}");
    }
    let mut plain = *header;
    plain[1] = b'Q';
    assert_eq!(Pgd::open(&plain, Some(&KEY)), Err(Error::NotPgd));
    let mut type2 = *header;
    type2[8] = 2;
    assert_eq!(Pgd::open(&type2, Some(&KEY)), Err(Error::Unsupported));
    let mut block = file[0x90 + BLOCK as usize..0x90 + 2 * BLOCK as usize].to_vec();
    pgd.decrypt_block(1, &mut block);
    assert_eq!(block, payload()[BLOCK as usize..2 * BLOCK as usize]);
}

#[test]
fn a_pgd_file_reads_as_its_decrypted_data_across_blocks_once_the_game_gives_its_key() {
    let (mut io, mut cpu, mut memory) = io();
    let fd = open(&mut io, &mut cpu, &mut memory, "disc0:/DATA.PGD");
    assert_eq!(set_key(&mut io, &mut cpu, &mut memory, fd, &KEY), 0);
    let mut got = read(&mut io, &mut cpu, &mut memory, fd, 1000);
    got.extend(read(&mut io, &mut cpu, &mut memory, fd, 1500));
    got.extend(read(&mut io, &mut cpu, &mut memory, fd, 4096));
    assert_eq!(got, payload(), "three reads, two of them across a block boundary, then the data's end");
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[fd, 0, 2]), 3000, "the end is the data's");
    assert_eq!(call(&mut io, &mut cpu, &mut memory, 0x6896_3324, &[fd, 2040, 0]), 2040);
    assert_eq!(read(&mut io, &mut cpu, &mut memory, fd, 16), payload()[2040..2056]);
}

#[test]
fn a_wrong_key_is_an_error_and_a_plain_file_reads_as_it_is() {
    let (mut io, mut cpu, mut memory) = io();
    let fd = open(&mut io, &mut cpu, &mut memory, "disc0:/DATA.PGD");
    assert_eq!(set_key(&mut io, &mut cpu, &mut memory, fd, b"another key 0123"), INVALID_HEADER);
    let plain = open(&mut io, &mut cpu, &mut memory, "disc0:/PLAIN.BIN");
    assert_eq!(set_key(&mut io, &mut cpu, &mut memory, plain, &KEY), 0);
    assert_eq!(read(&mut io, &mut cpu, &mut memory, plain, 3000), payload());
}

#[test]
fn an_edata_file_opens_after_the_licensee_key_is_set() {
    let (mut io, mut cpu, mut memory) = io();
    let fd = open(&mut io, &mut cpu, &mut memory, "disc0:/DLC.EDAT");
    assert_eq!(io.npdrm(0x08d9_8894, [fd, 0, 0, 0, 0, 0], &memory).unwrap(), 0x8055_0901, "no licensee key");
    memory.load(DATA - 0x100, &[0; 16]).unwrap();
    assert_eq!(io.npdrm(0xa133_6091, [DATA - 0x100, 0, 0, 0, 0, 0], &memory).unwrap(), 0);
    assert_eq!(io.npdrm(0x08d9_8894, [fd, 0, 0, 0, 0, 0], &memory).unwrap(), 0);
    assert_eq!(io.npdrm(0x219e_f5cc, [fd, 0, 0, 0, 0, 0], &memory).unwrap(), 3000);
    assert_eq!(read(&mut io, &mut cpu, &mut memory, fd, 4096), payload());
    let plain = open(&mut io, &mut cpu, &mut memory, "disc0:/PLAIN.BIN");
    assert_eq!(io.npdrm(0x08d9_8894, [plain, 0, 0, 0, 0, 0], &memory).unwrap(), 0, "not EDATA: as it is");
}
