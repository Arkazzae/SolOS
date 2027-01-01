//! CDVD RPC over the actual EE6 -> IOP10 / IOP9 -> EE5 DMA paths.
//! No service is called directly and no reply DMA is completed by the test.
use ps2::{
    Memory,
    cdvd_hle::{self, Drive, DriveProfile},
    disc_fs::{Disc, DiscError, Sector},
    iop_hle::{COMMAND_BUFFER, IopHle},
    sif_rpc::{self as wire, CommandHeader},
};
use std::{cell::RefCell, rc::Rc};

const EE_COMMAND: u32 = 0x40000;
const EE_SOURCE: u32 = 0x50000;
const EE_RESULT: u32 = 0x70000;
const EE_CLIENT: u32 = 0x71000;
const EE_REQUEST: u32 = 0x72000;
const DATA: u32 = 0x300000;
const REMAINDER: u32 = 0x380000;
const POSITION: u32 = 0x380100;
const SEARCH_RESULT: u32 = 0x380200;
const ASSET_LSN: u32 = 40;
const ASSET_SIZE: usize = 64 * 1024;
const RESULT_SENTINEL: u32 = 0xbbbb_bbbb;

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}
fn both16(bytes: &mut [u8], value: u16) {
    bytes[..2].copy_from_slice(&value.to_le_bytes());
    bytes[2..4].copy_from_slice(&value.to_be_bytes());
}
fn both32(bytes: &mut [u8], value: u32) {
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.to_be_bytes());
}
fn record(name: &[u8], extent: u32, size: u32, flags: u8) -> Vec<u8> {
    let mut out = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    out[0] = out.len() as u8;
    both32(&mut out[2..10], extent);
    both32(&mut out[10..18], size);
    out[18..25].copy_from_slice(&[124, 2, 3, 4, 5, 6, 0]);
    out[25] = flags;
    both16(&mut out[28..32], 1);
    out[32] = name.len() as u8;
    out[33..33 + name.len()].copy_from_slice(name);
    out
}

struct Image {
    bytes: Vec<u8>,
    reads: Rc<RefCell<Vec<u32>>>,
}
impl Disc for Image {
    fn sector_count(&self) -> Option<u64> {
        Some(80)
    }
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        let start = lba as usize * 2048;
        let bytes = self
            .bytes
            .get(start..start + 2048)
            .ok_or(DiscError::Invalid("test image LBA outside volume"))?;
        self.reads.borrow_mut().push(lba);
        out.copy_from_slice(bytes);
        Ok(())
    }
}
fn image() -> (Image, Vec<u8>) {
    // A complete ISO9660 volume, not merely sectors masquerading as a file.
    let mut bytes = vec![0; 80 * 2048];
    let pvd = &mut bytes[16 * 2048..17 * 2048];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[881] = 1;
    both32(&mut pvd[80..88], 80);
    both16(&mut pvd[120..124], 1);
    both16(&mut pvd[124..128], 1);
    both16(&mut pvd[128..132], 2048);
    both32(&mut pvd[132..140], 10);
    put(pvd, 140, 18);
    pvd[148..152].copy_from_slice(&19u32.to_be_bytes());
    pvd[156..190].copy_from_slice(&record(&[0], 20, 2048, 2));
    bytes[17 * 2048] = 255;
    bytes[17 * 2048 + 1..17 * 2048 + 6].copy_from_slice(b"CD001");
    bytes[17 * 2048 + 6] = 1;
    for (lba, big) in [(18, false), (19, true)] {
        let table = &mut bytes[lba * 2048..lba * 2048 + 10];
        table[0] = 1;
        table[2..6].copy_from_slice(&if big {
            20u32.to_be_bytes()
        } else {
            20u32.to_le_bytes()
        });
        table[6..8].copy_from_slice(&if big {
            1u16.to_be_bytes()
        } else {
            1u16.to_le_bytes()
        });
    }
    let mut at = 20 * 2048;
    for entry in [
        record(&[0], 20, 2048, 2),
        record(&[1], 20, 2048, 2),
        record(b"ASSET.BIN;1", ASSET_LSN, ASSET_SIZE as u32, 1),
    ] {
        bytes[at..at + entry.len()].copy_from_slice(&entry);
        at += entry.len();
    }
    let payload: Vec<u8> = (0..ASSET_SIZE)
        .map(|i| ((i * 17 + i / 2048 * 31 + 3) % 251) as u8)
        .collect();
    let start = ASSET_LSN as usize * 2048;
    bytes[start..start + payload.len()].copy_from_slice(&payload);
    (
        Image {
            bytes,
            reads: Rc::new(RefCell::new(Vec::new())),
        },
        payload,
    )
}

fn packet(command: u32, size: usize, option: u32) -> Vec<u8> {
    let mut bytes = vec![0; size];
    CommandHeader {
        packet_size: size as u8,
        data_size: 0,
        destination: 0,
        command,
        option,
    }
    .encode_into(&mut bytes)
    .unwrap();
    bytes
}
fn rpc(command: u32) -> Vec<u8> {
    let mut bytes = packet(command, 64, 0);
    for (offset, value) in [
        (16, 0x0005_0005),
        (20, EE_REQUEST),
        (24, 42),
        (28, EE_CLIENT),
    ] {
        put(&mut bytes, offset, value);
    }
    bytes
}
#[derive(Clone, Copy)]
struct Server {
    address: u32,
    buffer: u32,
}
struct Peer {
    memory: Memory,
    hle: IopHle,
    drive: Drive,
    reads: Rc<RefCell<Vec<u32>>>,
    payload: Vec<u8>,
}
impl Peer {
    fn new(profile: DriveProfile) -> Self {
        let mut memory = Memory::new();
        let mut hle = IopHle::boot(&mut memory).unwrap();
        let (drive, services) = cdvd_hle::services(profile);
        for (sid, capacity, backend) in services {
            hle.register_service(&mut memory, sid, capacity, backend)
                .unwrap();
        }
        let (image, payload) = image();
        let reads = image.reads.clone();
        hle.attach_disc(Box::new(image)).unwrap();
        memory.write_u32(0x1000_e000, 1).unwrap();
        let mut peer = Self {
            memory,
            hle,
            drive,
            reads,
            payload,
        };
        peer.arm_ee();
        let mut init = packet(wire::CMD_INIT, 20, 0);
        put(&mut init, 16, EE_COMMAND);
        peer.command(&init);
        peer.until_command();
        let ready = peer.take_command();
        assert_eq!(word(&ready, 8), wire::CMD_SET_SREG);
        assert_eq!((word(&ready, 16), word(&ready, 20)), (0, 1));
        peer.command(&packet(wire::CMD_INIT, 16, 1));
        peer.ticks(3);
        assert!(peer.hle.snapshot().peer_rpc_initialized);
        let init = peer.bind(cdvd_hle::INIT);
        peer.call(init, 0, &words(&[0]), 16);
        peer.until_command();
        assert_eq!(peer.memory.read_u32(EE_RESULT).unwrap(), 1);
        peer.take_command();
        assert!(peer.drive.snapshot().initialized);
        peer
    }
    fn arm_ee(&mut self) {
        self.memory.write_u32(0x1000_e010, 1 << 5).unwrap();
        self.memory.write_u32(0x1000_c000, 0x184).unwrap();
    }
    fn send(&mut self, destination: u32, bytes: &[u8], interrupt: bool, end: bool) {
        let qwc = bytes.len().div_ceil(16);
        let mut source = vec![0; 16 + qwc * 16];
        put(
            &mut source,
            0,
            destination | (u32::from(interrupt) << 30) | (u32::from(end) << 31),
        );
        put(&mut source, 4, qwc as u32 * 4);
        source[16..16 + bytes.len()].copy_from_slice(bytes);
        self.memory.load(EE_SOURCE, &source).unwrap();
        self.memory.write_u32(0x1000_c410, EE_SOURCE).unwrap();
        self.memory.write_u32(0x1000_c420, qwc as u32 + 1).unwrap();
        self.memory.write_u32(0x1000_c400, 0x100).unwrap();
    }
    fn command(&mut self, bytes: &[u8]) {
        self.send(COMMAND_BUFFER, bytes, true, true);
    }
    fn tick(&mut self) {
        self.memory.advance(1);
        assert_eq!(self.memory.device_error, None);
        self.hle.pump(&mut self.memory, 16).unwrap();
    }
    fn ticks(&mut self, count: usize) {
        for _ in 0..count {
            self.tick();
        }
    }
    fn until_command(&mut self) {
        for _ in 0..4096 {
            if self.memory.read_u8(EE_COMMAND).unwrap() != 0 {
                return;
            }
            self.tick();
        }
        panic!("reply did not reach EE: {:?}", self.hle.snapshot());
    }
    fn take_command(&mut self) -> Vec<u8> {
        let size = self.memory.read_u8(EE_COMMAND).unwrap() as usize;
        assert!(size >= 16);
        let bytes = self.memory.read(EE_COMMAND, size).unwrap().to_vec();
        self.memory.write_u32(EE_COMMAND, 0).unwrap();
        self.arm_ee();
        bytes
    }
    fn bind(&mut self, sid: u32) -> Server {
        let mut request = rpc(wire::CMD_RPC_BIND);
        put(&mut request, 32, sid);
        self.command(&request);
        self.until_command();
        let response = self.take_command();
        assert_eq!(word(&response, 8), wire::CMD_RPC_END);
        assert_eq!(word(&response, 32), wire::CMD_RPC_BIND);
        let server = Server {
            address: word(&response, 36),
            buffer: word(&response, 40),
        };
        assert_ne!(server.address, 0);
        assert_ne!(server.buffer, 0);
        server
    }
    fn call(&mut self, server: Server, function: u32, input: &[u8], receive_size: u32) {
        self.memory.load(EE_RESULT, &[0xbb; 16]).unwrap();
        self.send(server.buffer, input, false, false);
        // The argument buffer is itself transferred through the real bus.
        self.ticks(input.len().div_ceil(64) + 2);
        let mut request = rpc(wire::CMD_RPC_CALL);
        for (offset, value) in [
            (32, function),
            (36, input.len() as u32),
            (40, EE_RESULT),
            (44, receive_size),
            (48, 1),
            (52, server.address),
        ] {
            put(&mut request, offset, value);
        }
        self.command(&request);
    }
    fn assert_end(&mut self, result_size: u32) {
        let end = self.take_command();
        let header = CommandHeader::decode(&end).unwrap();
        assert_eq!(header.command, wire::CMD_RPC_END);
        assert_eq!(header.data_size, result_size);
        assert_eq!(header.destination, EE_RESULT);
        assert_eq!(word(&end, 28), EE_CLIENT);
        assert_eq!(word(&end, 32), wire::CMD_RPC_CALL);
        assert_eq!(word(&end, 24), 42);
    }
}

#[test]
fn sixty_four_kib_read_streams_data_before_rpc_result_and_end() {
    let mut peer = Peer::new(DriveProfile::default());
    let server = peer.bind(cdvd_hle::NCMD);
    peer.reads.borrow_mut().clear();
    peer.memory
        .load(DATA, &vec![0xcc; ASSET_SIZE + 16])
        .unwrap();
    peer.memory.load(REMAINDER, &[0xaa; 144]).unwrap();
    peer.memory.load(POSITION, &[0xaa; 16]).unwrap();
    let calls = peer.hle.snapshot().calls_executed;
    let transfers = peer.hle.snapshot().transfers_started;
    peer.call(
        server,
        1,
        &words(&[ASSET_LSN, 32, DATA, 0, REMAINDER, POSITION]),
        4,
    );
    let mut saw_result_before_end = false;
    for _ in 0..4096 {
        peer.tick();
        if peer.memory.read_u32(EE_RESULT).unwrap() != RESULT_SENTINEL {
            assert_eq!(peer.memory.read_u32(EE_RESULT).unwrap(), ASSET_SIZE as u32);
            assert_eq!(peer.memory.read(DATA, ASSET_SIZE).unwrap(), peer.payload);
            assert_eq!(peer.memory.read_u32(POSITION).unwrap(), ASSET_SIZE as u32);
            assert_eq!(peer.memory.read(REMAINDER, 8).unwrap(), &[0; 8]);
            if peer.memory.read_u8(EE_COMMAND).unwrap() == 0 {
                saw_result_before_end = true;
                assert!(peer.drive.snapshot().pending);
                assert_eq!(peer.drive.snapshot().read_bytes, 0);
            }
        }
        if peer.memory.read_u8(EE_COMMAND).unwrap() != 0 {
            break;
        }
    }
    assert!(saw_result_before_end, "scalar result must precede RPC END");
    peer.assert_end(4);
    let drive = peer.drive.snapshot();
    assert!(!drive.pending);
    assert_eq!(
        (drive.status, drive.current_lsn, drive.read_bytes),
        (10, 72, 65536)
    );
    assert_eq!(peer.hle.snapshot().calls_executed, calls + 1);
    // At least four actual payload transfers are needed for a 16 KiB stage.
    assert!(peer.hle.snapshot().transfers_started >= transfers + 8);
    assert_eq!(&*peer.reads.borrow(), &(40..72).collect::<Vec<_>>());
    assert_eq!(
        peer.memory.read(DATA + ASSET_SIZE as u32, 16).unwrap(),
        &[0xcc; 16]
    );
}

#[test]
fn full_real_fifo_keeps_read_pending_without_reexecuting_or_rereading() {
    let mut peer = Peer::new(DriveProfile::default());
    let server = peer.bind(cdvd_hle::NCMD);
    peer.reads.borrow_mut().clear();
    peer.memory.load(DATA, &vec![0xcc; ASSET_SIZE]).unwrap();
    peer.memory.write_u32(0x1000_c000, 0).unwrap(); // EE stops accepting SIF0.
    let calls = peer.hle.snapshot().calls_executed;
    peer.call(
        server,
        1,
        &words(&[ASSET_LSN, 32, DATA, 0, REMAINDER, POSITION]),
        4,
    );
    peer.ticks(64);
    assert_eq!(peer.memory.sif.fifo[0].free(), 0);
    assert_ne!(peer.memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
    assert_eq!(peer.hle.snapshot().calls_executed, calls + 1);
    assert!(peer.drive.snapshot().pending);
    assert_eq!(peer.drive.snapshot().status, 6);
    assert_eq!(peer.drive.snapshot().read_bytes, 0);
    assert_eq!(
        peer.memory.read(DATA, ASSET_SIZE).unwrap(),
        vec![0xcc; ASSET_SIZE]
    );
    assert_eq!(peer.memory.read_u32(EE_RESULT).unwrap(), RESULT_SENTINEL);
    assert_eq!(peer.memory.read_u32(EE_COMMAND).unwrap(), 0);
    let reads = peer.reads.borrow().clone();
    assert_eq!(reads, (40..48).collect::<Vec<_>>());
    let stopped = peer.hle.snapshot();
    peer.ticks(64);
    assert_eq!(*peer.reads.borrow(), reads);
    assert_eq!(peer.hle.snapshot().calls_executed, stopped.calls_executed);
    assert_eq!(
        peer.hle.snapshot().transfers_started,
        stopped.transfers_started
    );
    assert_eq!(
        peer.hle.snapshot().transfers_completed,
        stopped.transfers_completed
    );
    assert!(peer.drive.snapshot().pending);
    peer.arm_ee();
    peer.until_command();
    peer.assert_end(4);
    assert_eq!(peer.memory.read(DATA, ASSET_SIZE).unwrap(), peer.payload);
    assert_eq!(peer.drive.snapshot().read_bytes, ASSET_SIZE as u64);
    assert!(!peer.drive.snapshot().pending);
    assert_eq!(peer.hle.snapshot().calls_executed, calls + 1);
}

#[test]
fn unaligned_read_delivers_middle_and_sdk_boundary_records_through_dma() {
    for (version, alignment) in [(0x104, 16usize), (0x105, 64)] {
        let mut peer = Peer::new(DriveProfile {
            cdvdfsv_version: version,
            ..DriveProfile::default()
        });
        let server = peer.bind(cdvd_hle::NCMD);
        let total = 20 * 2048;
        let destination = DATA + 3;
        let prefix = alignment - 3;
        let suffix = 3;
        peer.memory.load(DATA, &vec![0xcc; total + 64]).unwrap();
        peer.memory.load(REMAINDER, &[0xaa; 160]).unwrap();
        peer.memory.load(POSITION, &[0xaa; 32]).unwrap();
        peer.call(
            server,
            1,
            &words(&[
                ASSET_LSN,
                20,
                destination | 0x8000_0000,
                0,
                REMAINDER,
                POSITION,
            ]),
            4,
        );
        peer.until_command();
        peer.assert_end(4);
        assert_eq!(peer.memory.read_u32(EE_RESULT).unwrap(), total as u32);
        assert_eq!(peer.memory.read_u32(POSITION).unwrap(), total as u32);
        let metadata = peer.memory.read(REMAINDER, 16 + 2 * alignment).unwrap();
        assert_eq!(
            (word(metadata, 0), word(metadata, 4)),
            (prefix as u32, suffix as u32)
        );
        assert_eq!(word(metadata, 8), destination | 0x8000_0000);
        assert_eq!(
            word(metadata, 12),
            (destination | 0x8000_0000) + total as u32 - 3
        );
        assert_eq!(&metadata[16..16 + prefix], &peer.payload[..prefix]);
        assert_eq!(
            &metadata[16 + alignment..16 + alignment + suffix],
            &peer.payload[total - suffix..total]
        );
        let middle = peer
            .memory
            .read(destination + prefix as u32, total - prefix - suffix)
            .unwrap();
        assert_eq!(middle, &peer.payload[prefix..total - suffix]);
        // Prefix/tail are the EE callback's responsibility, never rounded DMA writes.
        assert_eq!(
            peer.memory.read(destination, prefix).unwrap(),
            vec![0xcc; prefix]
        );
        assert_eq!(
            peer.memory.read(destination + total as u32 - 3, 3).unwrap(),
            &[0xcc; 3]
        );
        assert_eq!(peer.memory.read(DATA, 3).unwrap(), &[0xcc; 3]);
        assert_eq!(
            peer.memory.read(destination + total as u32, 16).unwrap(),
            &[0xcc; 16]
        );
        assert_eq!(peer.drive.snapshot().read_bytes, total as u64);
    }
}

#[test]
fn search_transfers_actual_iso_extent_size_name_date_and_flags_before_result() {
    let mut peer = Peer::new(DriveProfile::default());
    let server = peer.bind(cdvd_hle::SEARCH);
    let mut request = vec![0; 0x128];
    let path = b"cdrom0:\\ASSET.BIN;1\0";
    request[36..36 + path.len()].copy_from_slice(path);
    put(&mut request, 292, SEARCH_RESULT);
    peer.memory.load(SEARCH_RESULT, &[0xdd; 64]).unwrap();
    peer.call(server, 0, &request, 4);
    let mut saw_metadata_before_result = false;
    for _ in 0..128 {
        peer.tick();
        if peer.memory.read_u32(SEARCH_RESULT).unwrap() == ASSET_LSN
            && peer.memory.read_u32(EE_RESULT).unwrap() == RESULT_SENTINEL
        {
            saw_metadata_before_result = true;
        }
        if peer.memory.read_u8(EE_COMMAND).unwrap() != 0 {
            break;
        }
    }
    assert!(saw_metadata_before_result);
    peer.assert_end(4);
    assert_eq!(peer.memory.read_u32(EE_RESULT).unwrap(), 1);
    let found = peer.memory.read(SEARCH_RESULT, 36).unwrap();
    assert_eq!(word(found, 0), ASSET_LSN);
    assert_eq!(word(found, 4), ASSET_SIZE as u32);
    assert_eq!(&found[8..19], b"ASSET.BIN;1");
    assert_eq!(&found[24..32], &[1, 6, 5, 4, 3, 2, 0xe8, 7]);
    assert_eq!(word(found, 32), 1);
    assert_eq!(
        peer.memory.read(SEARCH_RESULT + 48, 16).unwrap(),
        &[0xdd; 16]
    );
}
