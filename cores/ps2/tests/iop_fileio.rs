//! Native `fileio` RPC service tests: `fioInit`, `fioOpen`, `fioRead`, `fioLseek`,
//! `fioWrite`, and `fioClose`.

use ps2::{
    Memory,
    disc_fs::DiscFs,
    iop_bios::Bios,
    iop_fileio::{
        CMD_FILEIO_REPLY, FIO_CLOSE, FIO_DCLOSE, FIO_DEVCTL, FIO_DOPEN, FIO_DREAD, FIO_INIT,
        FIO_LSEEK, FIO_OPEN, FIO_READ, FIO_REMOVE, FIO_WRITE, Fileio, SID,
    },
    iop_heap::SharedSysmem,
    iop_hle::{DmaSource, HleError, IopHle, RpcOutcome, RpcService, ServiceCall, ServiceContext},
    iop_ioman::{EACCES, EBADF, EINVAL, ENODEV, ENOENT, ENOTDIR},
};

#[path = "support/hle_disc.rs"]
mod hle_disc;

const INPUT: u32 = 0x10000;
const REPLY: u32 = 0x11000;

#[test]
fn sdk_fileio_wire_packets_can_save_list_and_remove() {
    // PS2SDK fileio-common.h: literal RPC ids and argument offsets, independent of the service's constants.
    let mut h = Harness::new();
    h.connect_card();
    let mut open = [0u8; 272];
    put(&mut open, 0, O_WRONLY | O_CREAT);
    open[4..14].copy_from_slice(b"mcs0:SAVE\0");
    h.begin(0, &open).unwrap();
    let fd = h.reply_i32(0);
    assert!(fd >= 2, "the SDK open packet must create the file: {fd}");

    let data = pattern(3000);
    h.memory.load(0x0020_0000, &data).unwrap();
    let mut write = [0u8; 32];
    put_i32(&mut write, 0, fd);
    put(&mut write, 4, 0x0020_0000);
    put(&mut write, 8, data.len() as u32);
    h.begin(3, &write).unwrap();
    assert_eq!(h.reply_i32(0), 3000);
    h.begin(1, &fd.to_le_bytes()).unwrap();
    assert_eq!(h.reply_i32(0), 0);

    let mut path = [0u8; 256];
    path[..6].copy_from_slice(b"mcs0:\0");
    h.begin(9, &path).unwrap();
    let dir = h.reply_i32(0);
    assert!(dir >= 2);
    let mut read_dir = [0u8; 8];
    put_i32(&mut read_dir, 0, dir);
    put(&mut read_dir, 4, 0x0030_0000);
    let mut names = Vec::new();
    for _ in 0..3 {
        h.begin(11, &read_dir).unwrap();
        assert_eq!(h.reply_i32(0), 1);
        let dma = h.backend.take_extra_dma();
        let DmaSource::Bytes(bytes) = &dma[0].source else {
            panic!("directory entry DMA")
        };
        let end = bytes[40..296].iter().position(|&b| b == 0).unwrap();
        names.push(bytes[40..40 + end].to_vec());
    }
    assert_eq!(names, [b".".to_vec(), b"..".to_vec(), b"SAVE".to_vec()]);
    h.begin(10, &dir.to_le_bytes()).unwrap();
    assert_eq!(h.reply_i32(0), 0);
    path.fill(0);
    path[..10].copy_from_slice(b"mcs0:SAVE\0");
    h.begin(6, &path).unwrap();
    assert_eq!(h.reply_i32(0), 0);
    assert!(
        h.memory
            .iop_hardware
            .sio2
            .card(0)
            .unwrap()
            .mc_list()
            .unwrap()
            .iter()
            .all(|e| e.name != b"SAVE")
    );
}

#[test]
fn sdk_unaligned_write_prefix_and_read_completion_are_preserved() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:UNALIGNED", O_WRONLY | O_CREAT);
    h.memory.load(0x0020_0003, &[0x55; 20]).unwrap();
    let mut packet = [0u8; 32];
    put_i32(&mut packet, 0, fd);
    put(&mut packet, 4, 0x0020_0003);
    put(&mut packet, 8, 20);
    put(&mut packet, 12, 13);
    packet[16..29].fill(0xaa);
    h.begin(3, &packet).unwrap();
    assert_eq!(h.reply_i32(0), 20);
    assert_eq!(h.close(fd), 0);

    let fd = h.open(b"mcs0:UNALIGNED", 1);
    let mut packet = [0u8; 16];
    put_i32(&mut packet, 0, fd);
    put(&mut packet, 4, 0x0030_0001);
    put(&mut packet, 8, 20);
    put(&mut packet, 12, 0x0031_0000);
    h.begin(2, &packet).unwrap();
    assert_eq!(h.reply_i32(0), 20);
    let dma = h.backend.take_extra_dma();
    assert_eq!(dma.len(), 2);
    let DmaSource::Bytes(bytes) = &dma[0].source else {
        panic!("file data DMA")
    };
    assert_eq!(bytes, &[vec![0xaa; 13], vec![0x55; 7]].concat());
    assert_eq!(dma[0].destination, 0x0030_0001);
    let DmaSource::Bytes(bytes) = &dma[1].source else {
        panic!("read completion DMA")
    };
    assert_eq!(bytes, &[0; 16]);
    assert_eq!(dma[1].destination, 0x0031_0000);
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_i32(bytes: &mut [u8], at: usize, value: i32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

struct Harness {
    memory: Memory,
    bios: Bios,
    disc: Option<DiscFs>,
    backend: Fileio,
}

impl Harness {
    fn new() -> Self {
        let mut memory = Memory::new();
        let bios = Bios::new(&mut memory, SharedSysmem::default()).unwrap();
        memory.load(0x1c00_0000 | REPLY, &[0xaa; 16]).unwrap();
        let disc = Some(DiscFs::new(Box::new(hle_disc::Image::new())).unwrap());
        Self {
            memory,
            bios,
            disc,
            backend: Fileio::new(),
        }
    }

    fn begin(&mut self, function: u32, input: &[u8]) -> Result<RpcOutcome, HleError> {
        self.memory.load(0x1c00_0000 | INPUT, input).unwrap();
        self.backend.begin(
            ServiceCall {
                function,
                buffer: INPUT,
                size: input.len() as u32,
                reply_buffer: REPLY,
            },
            ServiceContext {
                memory: &mut self.memory,
                disc: &mut self.disc,
                bios: &mut self.bios,
            },
        )
    }

    fn reply_word(&self, offset: usize) -> u32 {
        let bytes = self
            .memory
            .read(0x1c00_0000 | (REPLY + offset as u32), 4)
            .unwrap();
        u32::from_le_bytes(bytes.try_into().unwrap())
    }

    fn reply_i32(&self, offset: usize) -> i32 {
        self.reply_word(offset) as i32
    }

    fn connect_card(&mut self) {
        self.memory.iop_hardware.sio2.connect_card(0);
    }

    fn open(&mut self, path: &[u8], mode: u32) -> i32 {
        let mut packet = vec![0u8; 272];
        put(&mut packet, 0, mode);
        packet[4..4 + path.len()].copy_from_slice(path);
        self.begin(FIO_OPEN, &packet).unwrap();
        self.reply_i32(0)
    }

    fn write(&mut self, fd: i32, data: &[u8]) -> i32 {
        let mut packet = vec![0u8; 32];
        put_i32(&mut packet, 0, fd);
        self.memory.load(0x0020_0000, data).unwrap();
        put(&mut packet, 4, 0x0020_0000);
        put_i32(&mut packet, 8, data.len() as i32);
        self.begin(FIO_WRITE, &packet).unwrap();
        self.reply_i32(0)
    }

    fn read(&mut self, fd: i32, size: i32) -> (i32, Vec<u8>) {
        let mut packet = vec![0u8; 16];
        put_i32(&mut packet, 0, fd);
        put(&mut packet, 4, 0x0020_0000);
        put_i32(&mut packet, 8, size);
        self.begin(FIO_READ, &packet).unwrap();
        let result = self.reply_i32(0);
        let bytes = match self.backend.take_extra_dma().first().map(|d| &d.source) {
            Some(DmaSource::Bytes(bytes)) => bytes.clone(),
            _ => Vec::new(),
        };
        (result, bytes)
    }

    fn lseek(&mut self, fd: i32, offset: i32, whence: u32) -> i32 {
        let mut packet = vec![0u8; 16];
        put_i32(&mut packet, 0, fd);
        put_i32(&mut packet, 4, offset);
        put(&mut packet, 8, whence);
        self.begin(FIO_LSEEK, &packet).unwrap();
        self.reply_i32(0)
    }

    fn close(&mut self, fd: i32) -> i32 {
        let mut packet = vec![0u8; 4];
        put_i32(&mut packet, 0, fd);
        self.begin(FIO_CLOSE, &packet).unwrap();
        self.reply_i32(0)
    }

    fn remove(&mut self, path: &[u8]) -> i32 {
        let mut packet = vec![0u8; 256];
        packet[..path.len()].copy_from_slice(path);
        self.begin(FIO_REMOVE, &packet).unwrap();
        self.reply_i32(0)
    }

    fn dopen(&mut self, path: &[u8]) -> i32 {
        let mut packet = vec![0u8; 256];
        packet[..path.len()].copy_from_slice(path);
        self.begin(FIO_DOPEN, &packet).unwrap();
        self.reply_i32(0)
    }

    fn dread(&mut self, fd: i32) -> (i32, Vec<u8>) {
        let mut packet = vec![0u8; 16];
        put_i32(&mut packet, 0, fd);
        put(&mut packet, 4, 0x0020_0000);
        self.begin(FIO_DREAD, &packet).unwrap();
        let result = self.reply_i32(0);
        let bytes = match self.backend.take_extra_dma().first().map(|d| &d.source) {
            Some(DmaSource::Bytes(bytes)) => bytes.clone(),
            _ => Vec::new(),
        };
        (result, bytes)
    }

    fn dclose(&mut self, fd: i32) -> i32 {
        let mut packet = vec![0u8; 4];
        put_i32(&mut packet, 0, fd);
        self.begin(FIO_DCLOSE, &packet).unwrap();
        self.reply_i32(0)
    }
}

#[test]
fn fio_init_returns_status_zero_and_version_two() {
    let mut h = Harness::new();
    let outcome = h.begin(FIO_INIT, &[0u8; 8]).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_word(0), 0);
    assert_eq!(h.reply_word(4), 2);
}

/// FILEIO protocol 2200 (what Alien Hominid's library speaks): the init names the EE buffer the
/// answers go to and gets the module's version as digits; each call carries an EE semaphore, a
/// result pointer and a result size, and is answered by a generic reply written to the named
/// buffer and the SIF command 0x80000011, while the call itself only says it was taken.
#[test]
fn protocol_2200_answers_in_the_named_buffer_and_by_sif_command() {
    const BUFFER: u32 = 0x0040_0000;
    let mut h = Harness::new();
    let mut init = vec![0u8; 8];
    put(&mut init, 0, BUFFER);
    h.begin(FIO_INIT, &init).unwrap();
    assert_eq!(h.memory.read(0x1c00_0000 | REPLY, 8).unwrap(), b"3000....");
    let generic = |extras: &[ps2::iop_hle::ServiceDma]| {
        assert_eq!(extras[0].destination, BUFFER);
        let DmaSource::Bytes(bytes) = &extras[0].source else {
            panic!("a reply in bytes")
        };
        let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        // semaphore, command, result pointer, result size, result
        [word(0), word(4), word(8), word(12), word(16)]
    };
    let command_id = |commands: &[Vec<u8>]| {
        assert_eq!(commands.len(), 1);
        u32::from_le_bytes(commands[0][8..12].try_into().unwrap())
    };
    // A device control of cdrom0: that spins the disc at the stream's speed.
    let mut devctl = vec![0u8; 0x81c];
    put(&mut devctl, 0, 0x0c);
    put(&mut devctl, 4, 0x01ff_c260);
    put(&mut devctl, 8, 4);
    devctl[12..19].copy_from_slice(b"cdrom0:");
    put(&mut devctl, 0x80c, 0x4381);
    h.begin(FIO_DEVCTL, &devctl).unwrap();
    assert_eq!(h.reply_i32(0), 1);
    assert_eq!(
        generic(&h.backend.take_extra_dma()),
        [0x0c, 23, 0x01ff_c260, 4, 0]
    );
    assert_eq!(command_id(&h.backend.take_commands()), CMD_FILEIO_REPLY);
    // Open, read and close a file of the disc.
    let mut open = vec![0u8; 276];
    put(&mut open, 0, 7);
    put(&mut open, 4, 0x2000);
    put(&mut open, 8, 4);
    put(&mut open, 12, 1);
    open[20..39].copy_from_slice(b"cdrom0:\\DATA.BIN;1\0");
    h.begin(FIO_OPEN, &open).unwrap();
    assert_eq!(h.reply_i32(0), 1);
    let reply = generic(&h.backend.take_extra_dma());
    h.backend.take_commands();
    let fd = reply[4] as i32;
    assert_eq!((reply[0], reply[1], reply[2]), (7, 0, 0x2000));
    assert!(fd >= 2, "a descriptor: {fd}");
    let mut read = vec![0u8; 24];
    put(&mut read, 0, 8);
    put_i32(&mut read, 12, fd);
    put(&mut read, 16, 0x0030_0000);
    put(&mut read, 20, 100);
    h.begin(FIO_READ, &read).unwrap();
    let extras = h.backend.take_extra_dma();
    assert_eq!(extras.len(), 2, "the data, then the reply");
    assert_eq!(extras[0].destination, 0x0030_0000);
    let DmaSource::Bytes(data) = &extras[0].source else {
        panic!("data in bytes")
    };
    assert_eq!(&data[..], &hle_disc::payload()[..100]);
    assert_eq!(generic(&extras[1..])[..2], [8, 2]);
    h.backend.take_commands();
    let mut close = vec![0u8; 16];
    put(&mut close, 0, 9);
    put_i32(&mut close, 12, fd);
    h.begin(FIO_CLOSE, &close).unwrap();
    assert_eq!(generic(&h.backend.take_extra_dma())[4], 0);
}

#[test]
fn fio_open_read_lseek_close_flow() {
    let mut h = Harness::new();

    // 1. Open cdrom0:\DATA.BIN;1 (mode = 1 / RDONLY).
    let mut open_pkt = vec![0u8; 272];
    put(&mut open_pkt, 0, 1); // mode
    let path = b"cdrom0:\\DATA.BIN;1\0";
    open_pkt[4..4 + path.len()].copy_from_slice(path);

    let outcome = h.begin(FIO_OPEN, &open_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    let fd = h.reply_i32(0);
    assert_eq!(fd, 2);

    // 2. Read 100 bytes into EE buffer at 0x0020_0000.
    let mut read_pkt = vec![0u8; 16];
    put_i32(&mut read_pkt, 0, fd);
    put(&mut read_pkt, 4, 0x0020_0000); // ee_dest
    put_i32(&mut read_pkt, 8, 100); // size

    let outcome = h.begin(FIO_READ, &read_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), 100);

    let extras = h.backend.take_extra_dma();
    assert_eq!(extras.len(), 1);
    assert_eq!(extras[0].destination, 0x0020_0000);
    match &extras[0].source {
        DmaSource::Bytes(bytes) => {
            assert_eq!(bytes.len(), 100);
            assert_eq!(bytes.as_slice(), &hle_disc::payload()[..100]);
        }
        _ => panic!("expected DmaSource::Bytes"),
    }

    // 3. Lseek SEEK_SET (whence = 0) to 500.
    let mut lseek_pkt = vec![0u8; 12];
    put_i32(&mut lseek_pkt, 0, fd);
    put_i32(&mut lseek_pkt, 4, 500); // offset
    put(&mut lseek_pkt, 8, 0); // whence = SEEK_SET

    let outcome = h.begin(FIO_LSEEK, &lseek_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), 500);

    // 4. Close the file.
    let mut close_pkt = vec![0u8; 4];
    put_i32(&mut close_pkt, 0, fd);

    let outcome = h.begin(FIO_CLOSE, &close_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), 0);

    // 5. Subsequent read returns EBADF.
    let outcome = h.begin(FIO_READ, &read_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), EBADF);
}

#[test]
fn fio_open_missing_file_returns_enoent() {
    let mut h = Harness::new();
    let mut open_pkt = vec![0u8; 272];
    put(&mut open_pkt, 0, 1);
    let path = b"cdrom0:\\DOES_NOT_EXIST.BIN\0";
    open_pkt[4..4 + path.len()].copy_from_slice(path);

    let outcome = h.begin(FIO_OPEN, &open_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), ENOENT);
}

#[test]
fn fio_write_to_tty_succeeds_and_disc_returns_ebadf() {
    let mut h = Harness::new();

    // Write to fd 1 (tty) -> returns count.
    let mut write_pkt = vec![0u8; 32];
    put_i32(&mut write_pkt, 0, 1);
    put(&mut write_pkt, 4, 0x0010_0000);
    put_i32(&mut write_pkt, 8, 64);

    let outcome = h.begin(FIO_WRITE, &write_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), 64);

    // Open disc file -> fd 2.
    let mut open_pkt = vec![0u8; 272];
    put(&mut open_pkt, 0, 1);
    let path = b"cdrom0:\\DATA.BIN;1\0";
    open_pkt[4..4 + path.len()].copy_from_slice(path);
    h.begin(FIO_OPEN, &open_pkt).unwrap();

    // Write to fd 2 (disc file) -> EBADF.
    put_i32(&mut write_pkt, 0, 2);
    let outcome = h.begin(FIO_WRITE, &write_pkt).unwrap();
    assert_eq!(outcome, RpcOutcome::Ready(Some(REPLY)));
    assert_eq!(h.reply_i32(0), EBADF);
}

#[test]
fn console_boot_registers_fileio_service() {
    let mut memory = Memory::new();
    let hle = IopHle::boot_console(&mut memory, ps2::cdvd_hle::DriveProfile::default()).unwrap();
    let snapshot = hle.snapshot();
    assert!(snapshot.servers.iter().any(|(sid, ..)| *sid == SID));
}

// Saves on the memory card behind `mcs0:`. O_WRONLY, O_CREAT and O_TRUNC as
// the EE fileio client passes them through.
const O_WRONLY: u32 = 2;
const O_CREAT: u32 = 0x0200;
const O_TRUNC: u32 = 0x0400;

fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| (i.wrapping_mul(7) ^ (i >> 8)) as u8)
        .collect()
}

#[test]
fn mcs_open_without_a_card_is_enodev() {
    let mut h = Harness::new();
    assert_eq!(h.open(b"mcs0:\\SAVEDATA;1", 1), ENODEV);
}

#[test]
fn mcs_missing_save_without_create_is_enoent() {
    let mut h = Harness::new();
    h.connect_card();
    assert_eq!(h.open(b"mcs0:\\GHOST;1", 1), ENOENT);
    assert_eq!(h.open(b"mcs0:;", 1), EINVAL, "an empty name is no name");
    assert_eq!(
        h.open(
            b"mcs0:\\12345678901234567890123456789012;1",
            O_WRONLY | O_CREAT
        ),
        EINVAL,
        "MCMAN's save names are thirty-one characters"
    );
}

#[test]
fn mcs_save_written_and_read_back() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:\\SAVEDATA;1", O_WRONLY | O_CREAT);
    assert_eq!(fd, 2);
    let saved = pattern(800);
    assert_eq!(h.write(fd, &saved), 800);
    assert_eq!(h.close(fd), 0);

    let fd = h.open(b"mcs0:\\SAVEDATA;1", 1);
    let (count, bytes) = h.read(fd, 800);
    assert_eq!((count, bytes.as_slice()), (800, saved.as_slice()));
    assert_eq!(h.read(fd, 16).0, 0, "the save reads empty past its end");
    assert_eq!(h.close(fd), 0);
    assert!(
        h.memory.iop_hardware.sio2.card(0).unwrap().bytes_written() > 0,
        "a native save must mark the card written so --mc-file keeps it"
    );
}

#[test]
fn mcs_save_spans_clusters() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:\\BIGSAVE;1", O_WRONLY | O_CREAT);
    let saved = pattern(3000);
    assert_eq!(h.write(fd, &saved), 3000);
    assert_eq!(h.close(fd), 0);

    let fd = h.open(b"mcs0:\\BIGSAVE;1", 1);
    assert_eq!(h.lseek(fd, 1024, 0), 1024);
    let (count, bytes) = h.read(fd, 1024);
    assert_eq!((count, bytes.as_slice()), (1024, &saved[1024..2048]));
    let (count, bytes) = h.read(fd, 4096);
    assert_eq!((count, bytes.as_slice()), (952, &saved[2048..]));
    assert_eq!(h.close(fd), 0);
}

#[test]
fn mcs_create_keeps_or_clears_by_mode() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:\\KEEP;1", O_WRONLY | O_CREAT);
    let saved = pattern(50);
    assert_eq!(h.write(fd, &saved), 50);
    assert_eq!(h.close(fd), 0);

    // A plain create reopens the save as it was.
    let fd = h.open(b"mcs0:\\KEEP;1", O_WRONLY | O_CREAT);
    assert!(fd >= 0);
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\KEEP;1", 1);
    let (count, bytes) = h.read(fd, 50);
    assert_eq!((count, bytes.as_slice()), (50, saved.as_slice()));
    assert_eq!(h.close(fd), 0);

    // With TRUNC the save comes back empty.
    let fd = h.open(b"mcs0:\\KEEP;1", O_WRONLY | O_CREAT | O_TRUNC);
    assert!(fd >= 0);
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\KEEP;1", 1);
    assert_eq!(h.read(fd, 50).0, 0);
    assert_eq!(h.lseek(fd, 0, 2), 0, "SEEK_END knows the save shrank");
    assert_eq!(h.close(fd), 0);
}

#[test]
fn mcs_two_saves_keep_their_own_bytes() {
    let mut h = Harness::new();
    h.connect_card();
    let first = pattern(1500);
    let second = pattern(700);
    let fd = h.open(b"mcs0:\\FIRST;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &first), 1500);
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\SECOND;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &second), 700);
    assert_eq!(h.close(fd), 0);

    let fd = h.open(b"mcs0:\\FIRST;1", 1);
    let (_, bytes) = h.read(fd, 1500);
    assert_eq!(bytes.as_slice(), first.as_slice());
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\SECOND;1", 1);
    let (count, bytes) = h.read(fd, 700);
    assert_eq!((count, bytes.as_slice()), (700, second.as_slice()));
    assert_eq!(h.close(fd), 0);
}

#[test]
fn mcs_write_from_outside_ee_ram_is_einval() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:\\SHORT;1", O_WRONLY | O_CREAT);
    let mut packet = vec![0u8; 32];
    put_i32(&mut packet, 0, fd);
    put(&mut packet, 4, 0x01ff_fff0); // sixteen bytes left in EE RAM
    put_i32(&mut packet, 8, 64);
    h.begin(FIO_WRITE, &packet).unwrap();
    assert_eq!(h.reply_i32(0), EINVAL);
}

#[test]
fn mcs_write_to_a_read_only_open_is_ebadf() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:\\RO;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &pattern(8)), 8);
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\RO;1", 1);
    assert_eq!(h.write(fd, &pattern(8)), EBADF);
    assert_eq!(h.close(fd), 0);
}

#[test]
fn mcs_read_from_a_write_only_open_is_ebadf() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:WO", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, b"private save"), 12);
    assert_eq!(h.lseek(fd, 0, 0), 0);
    assert_eq!(h.read(fd, 12).0, EBADF);
}

#[test]
fn mcs_two_open_descriptors_share_the_current_save_extent() {
    let mut h = Harness::new();
    h.connect_card();
    let first = h.open(b"mcs0:SHARED", 3 | O_CREAT);
    let second = h.open(b"mcs0:SHARED", 3);
    assert_eq!(h.write(first, b"first"), 5);
    assert_eq!(h.lseek(second, 0, 2), 5);
    assert_eq!(h.write(second, b" second"), 7);
    assert_eq!(h.lseek(first, 0, 0), 0);
    assert_eq!(h.read(first, 20), (12, b"first second".to_vec()));
    assert_eq!(h.close(first), 0);
    assert_eq!(h.close(second), 0);
}

#[test]
fn mcs_seek_follows_mcman_and_zero_fills_holes() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:HOLE", 3 | O_CREAT);
    assert_eq!(h.write(fd, b"abc"), 3);
    assert_eq!(h.lseek(fd, -1, 2), 2);
    assert_eq!(h.read(fd, 1), (1, b"c".to_vec()));
    assert_eq!(h.lseek(fd, 6, 0), 6);
    assert_eq!(h.write(fd, b"z"), 1);
    assert_eq!(h.lseek(fd, -20, 2), 0);
    assert_eq!(h.read(fd, 10), (7, b"abc\0\0\0z".to_vec()));
}

#[test]
fn mcs_an_open_save_cannot_be_removed_and_reused() {
    let mut h = Harness::new();
    h.connect_card();
    let fd = h.open(b"mcs0:OPEN", 3 | O_CREAT);
    assert_eq!(h.write(fd, b"original"), 8);
    assert_eq!(h.remove(b"mcs0:OPEN"), EACCES);
    assert_eq!(h.lseek(fd, 0, 0), 0);
    assert_eq!(h.read(fd, 8), (8, b"original".to_vec()));
    assert_eq!(h.close(fd), 0);
    assert_eq!(h.remove(b"mcs0:OPEN"), 0);
}

#[test]
fn mcs_remove_blanks_the_entry_and_frees_clusters() {
    let mut h = Harness::new();
    h.connect_card();
    let first = pattern(800);
    let second = pattern(700);
    let fd = h.open(b"mcs0:\\FIRST;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &first), 800);
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\SECOND;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &second), 700);
    assert_eq!(h.close(fd), 0);

    assert_eq!(h.remove(b"mcs0:\\FIRST;1"), 0);
    assert_eq!(h.open(b"mcs0:\\FIRST;1", 1), ENOENT);
    let fd = h.open(b"mcs0:\\SECOND;1", 1);
    let (count, bytes) = h.read(fd, 700);
    assert_eq!((count, bytes.as_slice()), (700, second.as_slice()));
    assert_eq!(h.close(fd), 0);

    // A name just freed takes a save anew.
    let fresh = pattern(300);
    let fd = h.open(b"mcs0:\\FIRST;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &fresh), 300);
    assert_eq!(h.close(fd), 0);
    let fd = h.open(b"mcs0:\\FIRST;1", 1);
    let (count, bytes) = h.read(fd, 800);
    assert_eq!((count, bytes.as_slice()), (300, fresh.as_slice()));
    assert_eq!(h.close(fd), 0);
}

#[test]
fn mcs_remove_refuses_the_root_the_missing_and_the_disc() {
    let mut h = Harness::new();
    assert_eq!(h.remove(b"mcs0:\\GHOST;1"), ENODEV, "no card yet");
    assert_eq!(h.dopen(b"mcs0:"), ENODEV);
    h.connect_card();
    assert_eq!(h.remove(b"mcs0:\\GHOST;1"), ENOENT);
    assert_eq!(h.remove(b"mcs0:\\."), EINVAL);
    assert_eq!(h.remove(b"mcs0:\\..;1"), EINVAL);
    assert_eq!(h.remove(b"cdrom0:\\DATA.BIN;1"), -1, "cdrom has no remove");
    assert_eq!(h.remove(b"nowhere0:\\x"), ENODEV);
}

#[test]
fn mcs_dread_lists_the_directory_then_the_saves() {
    let mut h = Harness::new();
    h.connect_card();
    let alpha = pattern(100);
    let fd = h.open(b"mcs0:\\ALPHA;1", O_WRONLY | O_CREAT);
    assert_eq!(h.write(fd, &alpha), 100);
    assert_eq!(h.close(fd), 0);

    let dir = h.dopen(b"mcs0:\\");
    assert!(dir >= 0);
    let mut listed = Vec::new();
    loop {
        let (result, entry) = h.dread(dir);
        if result != 1 {
            break;
        }
        let mode = u32::from_le_bytes(entry[0..4].try_into().unwrap());
        let size = u32::from_le_bytes(entry[8..12].try_into().unwrap());
        let end = 40 + entry[40..296].iter().position(|&b| b == 0).unwrap();
        listed.push((entry[40..end].to_vec(), mode, size));
    }
    assert_eq!(
        listed,
        vec![
            (b".".to_vec(), 0x27, 3), // the root counts its three slots now
            (b"..".to_vec(), 0x26, 0),
            (b"ALPHA".to_vec(), 0x17, 100),
        ]
    );
    assert_eq!(h.dread(dir).0, 0, "past the last entry");
    assert_eq!(h.dclose(dir), 0);
    assert_eq!(h.dclose(dir), EBADF);

    // A file is no directory, and the disc's listing is not ours yet.
    assert_eq!(h.dopen(b"mcs0:\\ALPHA;1"), ENOTDIR);
    let fd = h.open(b"mcs0:\\ALPHA;1", 1);
    let mut packet = vec![0u8; 16];
    put_i32(&mut packet, 0, fd);
    put(&mut packet, 4, 0x0020_0000);
    h.begin(FIO_DREAD, &packet).unwrap();
    assert_eq!(h.reply_i32(0), EBADF);
    assert_eq!(h.close(fd), 0);
    let mut packet = vec![0u8; 256];
    packet[..b"cdrom0:\0".len()].copy_from_slice(b"cdrom0:\0");
    assert!(
        matches!(h.begin(FIO_DOPEN, &packet), Err(HleError::Invalid { .. })),
        "a disc listing stops with an error, not a made-up one"
    );
}
