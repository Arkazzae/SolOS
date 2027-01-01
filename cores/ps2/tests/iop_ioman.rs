//! Native ioman on the disc: the file calls themselves, then an IRX that
//! imports them and reads a file through the BIOS.
use ps2::{
    Memory,
    cdvd_hle::DriveProfile,
    disc_fs::DiscFs,
    iop_bios::ModuleState,
    iop_hle::IopHle,
    iop_ioman::{EBADF, EBUSY, EINVAL, EIO, EMFILE, ENODEV, ENOENT, Ioman},
    mc::MemoryCard,
};
#[path = "support/hle_disc.rs"]
mod hle_disc;
use hle_disc::{Image, payload};

/// Both slots empty, for tests that open no card file.
fn empty_cards() -> [MemoryCard; 2] {
    [MemoryCard::new(), MemoryCard::new()]
}

fn cards_mut(cards: &mut [MemoryCard; 2]) -> [&mut MemoryCard; 2] {
    let [first, second] = cards;
    [first, second]
}

const RDONLY: u32 = 1;
const STREAM: u32 = 0x4000_0000;
const CACHE: u32 = 0x1000_0000;

fn disc() -> DiscFs {
    DiscFs::new(Box::new(Image::new())).unwrap()
}
fn bytes(range: std::ops::Range<usize>) -> Vec<u8> {
    payload()[range].to_vec()
}

#[test]
fn disc_files_come_after_the_two_tty_descriptors() {
    let mut fs = disc();
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN;1", RDONLY),
        Ok(2)
    );
    assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"  cdrom:data.bin", RDONLY), Ok(3));
    assert_eq!(io.close(2), 0);
    assert_eq!(io.close(2), EBADF);
    assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:DATA.BIN", RDONLY), Ok(2));
}

#[test]
fn missing_files_devices_and_descriptors() {
    let mut fs = disc();
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\NONE.BIN", RDONLY),
        Ok(ENOENT)
    );
    assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\", RDONLY), Ok(ENOENT));
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom2:\\DATA.BIN", RDONLY),
        Ok(ENOENT)
    );
    // Device names are case-sensitive, and memory cards need MCMAN's driver.
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"CDROM0:\\DATA.BIN", RDONLY),
        Ok(ENODEV)
    );
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"mc0:/BESLES/save", RDONLY),
        Ok(ENODEV)
    );
    assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"DATA.BIN", RDONLY), Ok(ENODEV));
    assert_eq!(io.open(None, cards_mut(&mut cards), b"cdrom0:\\DATA.BIN", RDONLY), Ok(EBUSY));
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN", CACHE | RDONLY),
        Ok(ENODEV)
    );
    // Synthetic rom0:ROMVER serves the BIOS version; other rom0: paths return ENOENT.
    let rom_fd = io.open(Some(&mut fs), cards_mut(&mut cards), b"rom0:ROMVER", RDONLY).unwrap();
    assert_eq!(rom_fd, 2);
    assert_eq!(io.read(None, cards_mut(&mut cards), rom_fd, 16), (16, b"0160AC20010427\n\0".to_vec()));
    assert_eq!(io.close(rom_fd), 0);
    assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"rom0:NONEXISTENT", RDONLY), Ok(ENOENT));
    assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"rom1:ROMVER", RDONLY), Ok(ENODEV));
    // What a retail console has and this does not stops with an error.
    assert!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom1:\\DATA.BIN", RDONLY)
            .is_err()
    );
    assert!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN", STREAM | RDONLY)
            .is_err()
    );
    for fd in 2..16 {
        assert_eq!(io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN", RDONLY), Ok(fd));
    }
    assert_eq!(
        io.open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN", RDONLY),
        Ok(EMFILE)
    );
    assert_eq!(io.close(-1), EBADF);
    assert_eq!(io.close(16), EBADF);
}

#[test]
fn reads_cross_sectors_and_stop_at_the_end() {
    let mut fs = disc();
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    let fd = io
        .open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN;1", RDONLY)
        .unwrap();
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, 2000), (2000, bytes(0..2000)));
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, 2000), (1000, bytes(2000..3000)));
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, 2000), (0, Vec::new()));
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, -1), (EINVAL, Vec::new()));
    assert_eq!(io.read(None, cards_mut(&mut cards), fd, 16), (EBUSY, Vec::new()));
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), 5, 16), (EBADF, Vec::new()));
}

#[test]
fn lseek_follows_cdvdman() {
    let mut fs = disc();
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    let fd = io
        .open(Some(&mut fs), cards_mut(&mut cards), b"cdrom0:\\DATA.BIN;1", RDONLY)
        .unwrap();
    assert_eq!(io.lseek(fd, 2040, 0), 2040);
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, 16), (16, bytes(2040..2056)));
    assert_eq!(io.lseek(fd, -56, 1), 2000);
    // cdvdman's SEEK_END is the size minus the offset, not plus.
    assert_eq!(io.lseek(fd, 100, 2), 2900);
    assert_eq!(io.lseek(fd, 0, 2), 3000);
    assert_eq!(io.lseek(fd, 5000, 0), 3000);
    assert_eq!(io.lseek(fd, 0, 3), EINVAL);
    // Kept and returned as is: the caller sees an error, the next read fails.
    assert_eq!(io.lseek(fd, -10, 0), -10);
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, 16), (EIO, Vec::new()));
    assert_eq!(io.lseek(9, 0, 0), EBADF);
}

#[test]
fn tty_descriptors_answer_zero() {
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    assert_eq!(io.read(None, cards_mut(&mut cards), 0, 16), (0, Vec::new()));
    assert_eq!(io.read(None, cards_mut(&mut cards), 1, 16), (EBADF, Vec::new()), "1 is write-only");
    assert_eq!(io.lseek(1, 4, 0), 0);
    assert_eq!(io.close(1), 0);
    assert_eq!(io.open(None, cards_mut(&mut cards), b"tty00:", 2), Ok(1));
}

#[test]
fn raw_lsn_files_need_no_lookup() {
    let mut fs = disc();
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    let fd = io
        .open(None, cards_mut(&mut cards), b"cdrom0:sce_cdvd_lsn22_size10", RDONLY)
        .unwrap();
    assert_eq!(io.read(Some(&mut fs), cards_mut(&mut cards), fd, 64), (10, bytes(0..10)));
    assert_eq!(io.open(None, cards_mut(&mut cards), b"cdrom0:sce_cdvd_lsn22", RDONLY), Ok(ENOENT));
}

// IRX modules that call ioman, modload and cdvdman through the BIOS. Code
// and its functions live below 0x500, import tables from 0x500, strings and
// results from 0x700 (data) and buffers from 0x800 (BSS).
const GP: u32 = 0x800;

fn put(b: &mut [u8], at: usize, value: u32) {
    b[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(b: &mut [u8], at: usize, value: u16) {
    b[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn imm(op: u32, rs: u32, rt: u32, n: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(n as u16)
}
fn ptr(rt: u32, offset: u32) -> u32 {
    imm(9, 28, rt, offset as i32 - GP as i32)
}
fn save(rt: u32, offset: u32) -> u32 {
    imm(0x2b, 28, rt, offset as i32 - GP as i32)
}
fn load(rt: u32, offset: u32) -> u32 {
    imm(0x23, 28, rt, offset as i32 - GP as i32)
}
fn li(rt: u32, n: i32) -> u32 {
    imm(9, 0, rt, n)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(address: u32) -> u32 {
    0x0c00_0000 | address >> 2
}
fn call(stub: u32, result: u32) -> [u32; 3] {
    [jal(stub), 0, save(2, result)]
}
const RETURN: [u32; 2] = [0x03e0_0008, 0];
/// The address of import ORDINAL's stub in a table at AT.
fn stub(at: u32, ordinals: &[u16], ordinal: u16) -> u32 {
    at + 20 + 8 * ordinals.iter().position(|&o| o == ordinal).unwrap() as u32
}

type Import<'a> = (u32, [u8; 8], u16, &'a [u16]);

/// CODE at 0 ends by returning 0 to the loader through s7.
fn irx(
    code: &[u32],
    functions: &[(u32, &[u32])],
    imports: &[Import],
    strings: &[(u32, &[u8])],
) -> Vec<u8> {
    const LOAD: usize = 0x100;
    const INFO: usize = 0x900;
    const SH: usize = 0x940;
    const REL: usize = 0x9c0;
    let mut text = vec![(
        0,
        [&[mov(23, 31)][..], code, &[li(2, 0), 23 << 21 | 8, 0]].concat(),
    )];
    text.extend(functions.iter().map(|&(at, f)| (at, f.to_vec())));
    let rels: Vec<u32> = text
        .iter()
        .flat_map(|(at, words)| {
            words
                .iter()
                .enumerate()
                .filter(|(_, w)| *w >> 26 == 3)
                .map(move |(i, _)| at + i as u32 * 4)
        })
        .collect();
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
    // IOPMOD, then the module: 0x800 bytes in the file, 0xa00 in RAM.
    let headers = [0x7000_0080, INFO as u32, 0, 0, 24, 24, 4, 4];
    let headers = headers
        .into_iter()
        .chain([1, LOAD as u32, 0, 0, 0x800, 0xa00, 7, 16]);
    for (i, v) in headers.enumerate() {
        put(&mut b, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0, GP, 0x700, 0x100, 0x200]
        .into_iter()
        .enumerate()
    {
        put(&mut b, INFO + i * 4, v);
    }
    for (at, words) in text {
        assert!(
            at as usize + words.len() * 4 <= 0x500,
            "code reaches the imports"
        );
        for (i, w) in words.into_iter().enumerate() {
            put(&mut b, LOAD + at as usize + i * 4, w);
        }
    }
    for &(at, name, version, ordinals) in imports {
        let at = LOAD + at as usize;
        put(&mut b, at, 0x41e0_0000);
        half(&mut b, at + 8, version);
        b[at + 12..at + 20].copy_from_slice(&name);
        for (i, &o) in ordinals.iter().enumerate() {
            put(&mut b, at + 20 + i * 8, 0x03e0_0008);
            put(&mut b, at + 24 + i * 8, 0x2400_0000 | u32::from(o));
        }
    }
    for &(at, text) in strings {
        let at = LOAD + at as usize;
        b[at..at + text.len()].copy_from_slice(text);
    }
    put(&mut b, SH + 44, 9);
    put(&mut b, SH + 56, REL as u32);
    put(&mut b, SH + 60, rels.len() as u32 * 8);
    put(&mut b, SH + 76, 8);
    for (i, offset) in rels.into_iter().enumerate() {
        put(&mut b, REL + i * 8, offset);
        put(&mut b, REL + i * 8 + 4, 4);
    }
    b
}

struct Run {
    memory: Memory,
    base: u32,
}
impl Run {
    /// Loads and starts the module and steps the IOP until it returns 0.
    fn new(profile: DriveProfile, module: &[u8]) -> Self {
        let mut memory = Memory::new();
        let mut hle = IopHle::boot_console(&mut memory, profile).unwrap();
        hle.attach_disc(Box::new(Image::new())).unwrap();
        let id = hle.load_module(&mut memory, module).unwrap();
        let base = hle.bios().module_status(id).unwrap().base;
        hle.start_module(&mut memory, id, &[]).unwrap();
        for _ in 0..1000 {
            if hle.bios().module_status(id).unwrap().state == ModuleState::Returned(0) {
                return Self { memory, base };
            }
            hle.advance_bios(&mut memory, 1).unwrap();
        }
        panic!("the module did not return 0");
    }
    fn word(&self, offset: u32) -> i32 {
        self.memory
            .read_u32(0x1c00_0000 | (self.base + offset))
            .unwrap() as i32
    }
    fn bytes(&self, offset: u32, count: usize) -> Vec<u8> {
        self.memory
            .read(0x1c00_0000 | (self.base + offset), count)
            .unwrap()
            .to_vec()
    }
}

const IOMAN: &[u16] = &[4, 5, 6, 8, 20, 21];

#[test]
fn an_irx_reads_a_disc_file_through_ioman() {
    let s = |ordinal| stub(0x500, IOMAN, ordinal);
    let (open, close, read, lseek) = (s(4), s(5), s(6), s(8));
    const NAME: u32 = 0x700;
    const MISSING: u32 = 0x720;
    const FD: u32 = 0x780;
    const BUFFER1: u32 = 0x900;
    const BUFFER2: u32 = 0x920;
    let mut code = vec![
        ptr(4, NAME),
        li(5, RDONLY as i32),
        jal(open),
        0,
        mov(16, 2),
        save(2, FD),
    ];
    code.extend([mov(4, 16), ptr(5, BUFFER1), li(6, 16)]);
    code.extend(call(read, FD + 4));
    code.extend([mov(4, 16), li(5, 2040), li(6, 0)]);
    code.extend(call(lseek, FD + 8));
    code.extend([mov(4, 16), ptr(5, BUFFER2), li(6, 16)]);
    code.extend(call(read, FD + 12));
    code.extend([mov(4, 16), li(5, 0), li(6, 2)]);
    code.extend(call(lseek, FD + 16));
    code.push(mov(4, 16));
    code.extend(call(close, FD + 20));
    code.push(mov(4, 16));
    code.extend(call(close, FD + 24));
    code.extend([ptr(4, MISSING), li(5, RDONLY as i32)]);
    code.extend(call(open, FD + 28));
    let module = irx(
        &code,
        &[],
        &[(0x500, *b"ioman\0\0\0", 0x101, IOMAN)],
        &[
            (NAME, b"cdrom0:\\DATA.BIN;1\0"),
            (MISSING, b"cdrom0:\\NONE.BIN;1\0"),
        ],
    );
    let run = Run::new(DriveProfile::default(), &module);
    let results: Vec<i32> = (0..8).map(|i| run.word(FD + i * 4)).collect();
    // fd, read, lseek, read, lseek to the end, close, close again, a missing file
    assert_eq!(results, [2, 16, 2040, 16, 3000, 0, EBADF, ENOENT]);
    assert_eq!(run.bytes(BUFFER1, 16), bytes(0..16));
    assert_eq!(run.bytes(BUFFER2, 16), bytes(2040..2056));
}

/// MCMAN's start: DelDrv("mc"), AddDrv with the driver's init run as guest
/// code, SetCheckKelfPathCallback, and the drive's clock from cdvdman.
#[test]
fn an_irx_adds_and_removes_a_driver_and_reads_the_clock() {
    let s = |ordinal| stub(0x500, IOMAN, ordinal);
    let (open, add, delete) = (s(4), s(20), s(21));
    let kelf = stub(0x580, &[13], 13);
    let (read_clock, rc) = (stub(0x5c0, &[24, 51], 24), stub(0x5c0, &[24, 51], 51));
    const INIT: u32 = 0x400;
    const DEINIT: u32 = 0x440;
    const MC: u32 = 0x700;
    const TTY: u32 = 0x704;
    const TTY_PATH: u32 = 0x708;
    const RESULTS: u32 = 0x780;
    const CLOCK1: u32 = 0x7b0;
    const CLOCK2: u32 = 0x7b8;
    const DEVICE: u32 = 0x900;
    const FAILING: u32 = 0x920;
    const OPS: u32 = 0x940;
    const INIT_ARG: u32 = 0x990;
    const INIT_CALLS: u32 = 0x994;
    const INIT_RESULT: u32 = 0x998;
    const DEINIT_ARG: u32 = 0x99c;
    // init(device) notes its argument and returns INIT_RESULT; deinit returns 5.
    let init = [
        save(4, INIT_ARG),
        load(8, INIT_CALLS),
        0,
        imm(9, 8, 8, 1),
        save(8, INIT_CALLS),
        load(2, INIT_RESULT),
        0,
        RETURN[0],
        RETURN[1],
    ];
    let deinit = [save(4, DEINIT_ARG), li(2, 5), RETURN[0], RETURN[1]];
    // Two iop_io_device_t named "mc" ({name, type, version, desc, ops}).
    let mut code = vec![];
    for device in [DEVICE, FAILING] {
        code.extend([
            ptr(8, MC),
            save(8, device),
            ptr(8, OPS),
            save(8, device + 16),
        ]);
    }
    code.extend([ptr(8, INIT), save(8, OPS), ptr(8, DEINIT), save(8, OPS + 4)]);
    let r = |i: u32| RESULTS + i * 4;
    code.push(ptr(4, MC));
    code.extend(call(delete, r(0)));
    code.push(ptr(4, DEVICE));
    code.extend(call(add, r(1)));
    code.extend([li(8, -1), save(8, INIT_RESULT), ptr(4, FAILING)]);
    code.extend(call(add, r(2)));
    code.push(ptr(4, MC));
    code.extend(call(delete, r(3)));
    code.push(ptr(4, MC));
    code.extend(call(delete, r(4)));
    code.push(ptr(4, TTY));
    code.extend(call(delete, r(5)));
    code.extend([ptr(4, TTY_PATH), li(5, 2)]);
    code.extend(call(open, r(6)));
    code.extend([li(2, 77), li(4, 0x1234)]);
    code.extend(call(kelf, r(7)));
    code.push(ptr(4, CLOCK1));
    code.extend(call(read_clock, r(8)));
    code.push(ptr(4, CLOCK2));
    code.extend(call(rc, r(9)));
    let module = irx(
        &code,
        &[(INIT, &init), (DEINIT, &deinit)],
        &[
            (0x500, *b"ioman\0\0\0", 0x104, IOMAN),
            (0x580, *b"modload\0", 0x105, &[13]),
            (0x5c0, *b"cdvdman\0", 0x101, &[24, 51]),
        ],
        &[(MC, b"mc\0"), (TTY, b"tty\0"), (TTY_PATH, b"tty00:\0")],
    );
    // A pad byte and month bit 7 that sceCdReadClock clears and sceCdRC keeps.
    let clock = [0, 0x56, 0x34, 0x12, 0x99, 0x31, 0x92, 0x26];
    let profile = DriveProfile {
        rtc: Some(clock),
        ..DriveProfile::default()
    };
    let run = Run::new(profile, &module);
    let results: Vec<i32> = (0..10).map(|i| run.word(r(i))).collect();
    // DelDrv of no "mc", AddDrv, AddDrv whose init fails, DelDrv, DelDrv of
    // the failed one (gone), DelDrv("tty"), open on tty, the KELF setter
    // (v0 kept), sceCdReadClock, sceCdRC.
    assert_eq!(results, [-1, 0, -1, 0, -1, 0, ENODEV, 77, 1, 1]);
    assert_eq!(run.word(INIT_CALLS), 2);
    assert_eq!(run.word(INIT_ARG) as u32, run.base + FAILING);
    assert_eq!(run.word(DEINIT_ARG) as u32, run.base + DEVICE);
    assert_eq!(
        run.bytes(CLOCK1, 8),
        [0, 0x56, 0x34, 0x12, 0, 0x31, 0x12, 0x26]
    );
    assert_eq!(run.bytes(CLOCK2, 8), clock);
}

#[test]
fn devices_a_module_added() {
    let mut io = Ioman::new();
    let mut cards = empty_cards();
    assert_eq!(io.find_device(b"mc"), None);
    let slot = io.add_device(b"mc", 0x1234).unwrap();
    assert_eq!(slot, 3, "after tty, rom and cdrom");
    assert_eq!(io.device_initialized(slot, 0), 0);
    assert_eq!(io.find_device(b"mc"), Some((3, Some(0x1234))));
    assert_eq!(io.find_device(b"cdrom"), Some((2, None)));
    // Its files are guest code this does not call yet.
    assert!(io.open(None, cards_mut(&mut cards), b"mc0:/BESLES/icon.sys", RDONLY).is_err());
    io.remove_device(slot);
    assert_eq!(io.open(None, cards_mut(&mut cards), b"mc0:/BESLES/icon.sys", RDONLY), Ok(ENODEV));
    for slot in 3..16 {
        assert_eq!(io.add_device(b"x", 0), Some(slot));
    }
    assert_eq!(io.add_device(b"x", 0), None);
}
