use ps2::{
    Memory,
    cdvd_hle::{self, Drive, DriveProfile, ServiceRegistration},
    disc_fs::{Disc, DiscError, DiscFs, Sector},
    iop_hle::{DmaSource, HleError, ServiceDma},
};
use std::{cell::RefCell, rc::Rc};

const INPUT: u32 = 0x50000;
const REPLY: u32 = 0x60000;
const DESTINATION: u32 = 0x300000;
const REMAINDER: u32 = 0x380000;
const POSITION: u32 = 0x380100;

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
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
    out[18..25].copy_from_slice(&[124, 2, 29, 13, 14, 15, 4]);
    out[25] = flags;
    both16(&mut out[28..32], 1);
    out[32] = name.len() as u8;
    out[33..33 + name.len()].copy_from_slice(name);
    out
}
fn image() -> Vec<u8> {
    let mut bytes = vec![0; 96 * 2048];
    let pvd = &mut bytes[16 * 2048..17 * 2048];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[881] = 1;
    both32(&mut pvd[80..88], 96);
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
        record(b"DATA.BIN;1", 24, 5000, 1),
    ] {
        bytes[at..at + entry.len()].copy_from_slice(&entry);
        at += entry.len();
    }
    for (index, byte) in bytes[24 * 2048..].iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(17).wrapping_add(3);
    }
    bytes
}
struct Image {
    data: Vec<u8>,
    reads: Rc<RefCell<Vec<u32>>>,
    fail: Rc<RefCell<Option<u32>>>,
}
impl Disc for Image {
    fn sector_count(&self) -> Option<u64> {
        Some((self.data.len() / 2048) as u64)
    }
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        self.reads.borrow_mut().push(lba);
        if *self.fail.borrow() == Some(lba) {
            return Err(DiscError::Backend("injected sector failure".into()));
        }
        let start = lba as usize * 2048;
        let sector = self
            .data
            .get(start..start + 2048)
            .ok_or(DiscError::Invalid("outside fixture"))?;
        out.copy_from_slice(sector);
        Ok(())
    }
}
struct Harness {
    memory: Memory,
    disc: Option<DiscFs>,
    drive: Drive,
    services: Vec<ServiceRegistration>,
    reads: Rc<RefCell<Vec<u32>>>,
    fail: Rc<RefCell<Option<u32>>>,
}
impl Harness {
    fn new(profile: DriveProfile, mounted: bool) -> Self {
        let reads = Rc::new(RefCell::new(Vec::new()));
        let fail = Rc::new(RefCell::new(None));
        let disc = if mounted {
            Some(
                DiscFs::new(Box::new(Image {
                    data: image(),
                    reads: reads.clone(),
                    fail: fail.clone(),
                }))
                .unwrap(),
            )
        } else {
            None
        };
        let (drive, services) = cdvd_hle::services(profile);
        Self {
            memory: Memory::new(),
            disc,
            drive,
            services,
            reads,
            fail,
        }
    }
    fn call(
        &mut self,
        sid: u32,
        function: u32,
        bytes: &[u8],
    ) -> Result<([u8; 16], Vec<ServiceDma>), HleError> {
        self.memory.load(0x1c00_0000 | INPUT, bytes).unwrap();
        let backend = &mut self
            .services
            .iter_mut()
            .find(|entry| entry.0 == sid)
            .unwrap()
            .2;
        let pointer = backend.call(
            function,
            INPUT,
            bytes.len() as u32,
            REPLY,
            &mut self.memory,
            &mut self.disc,
        )?;
        assert_eq!(pointer, Some(REPLY));
        let output = self
            .memory
            .read(0x1c00_0000 | REPLY, 16)
            .unwrap()
            .try_into()
            .unwrap();
        let transfers = backend.take_extra_dma();
        assert!(transfers.len() <= backend.max_extra_dma());
        Ok((output, transfers))
    }
    fn complete(&mut self, sid: u32) {
        self.services
            .iter_mut()
            .find(|entry| entry.0 == sid)
            .unwrap()
            .2
            .transfer_complete();
    }
    fn scalar(&mut self, sid: u32, function: u32, input: &[u32]) -> u32 {
        let (reply, extras) = self.call(sid, function, &words(input)).unwrap();
        assert!(extras.is_empty());
        self.complete(sid);
        word(&reply, 0)
    }
    fn init(&mut self) {
        assert_eq!(self.scalar(cdvd_hle::INIT, 0, &[0]), 1);
    }
}
fn dma_bytes(transfer: &ServiceDma) -> &[u8] {
    match &transfer.source {
        DmaSource::Bytes(bytes) => bytes,
        _ => panic!("expected resident metadata"),
    }
}

#[test]
fn init_and_exit_change_real_drive_state_and_report_the_explicit_hle_profile() {
    let profile = DriveProfile {
        cdvdfsv_version: 0x123,
        cdvdman_version: 0x456,
        ..DriveProfile::default()
    };
    let mut h = Harness::new(profile, true);
    assert_eq!(h.scalar(cdvd_hle::READY, 0, &[1]), 6);
    let (reply, extras) = h.call(cdvd_hle::INIT, 0, &words(&[0])).unwrap();
    assert_eq!(reply.as_slice(), words(&[1, 0x123, 0x456, 0]));
    assert!(extras.is_empty());
    assert!(h.drive.snapshot().initialized);
    h.complete(cdvd_hle::INIT);
    assert_eq!(h.scalar(cdvd_hle::READY, 0, &[1]), 2);
    assert_eq!(h.scalar(cdvd_hle::READY_ALT, 0, &[0]), 2);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 0x0a);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x22, &[2]), 1);
    assert_eq!(h.drive.snapshot().media_mode, 2);
    assert_eq!(h.scalar(cdvd_hle::INIT, 0, &[5]), 1);
    assert!(!h.drive.snapshot().initialized);
    assert_eq!(h.scalar(cdvd_hle::READY, 0, &[1]), 6);
    let mut empty = Harness::new(DriveProfile::default(), false);
    assert_eq!(empty.scalar(cdvd_hle::INIT, 0, &[1]), 1); // initialize library without media
    assert_eq!(empty.scalar(cdvd_hle::READY, 0, &[1]), 6);
    assert_eq!(empty.scalar(cdvd_hle::SCMD, 3, &[]), 0);
}

#[test]
fn type_clock_and_toc_are_not_invented_but_explicit_clock_and_type_are_usable() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    for (sid, function, input) in [
        (cdvd_hle::SCMD, 3, vec![]),
        (cdvd_hle::SCMD, 1, vec![]),
        (cdvd_hle::NCMD, 4, words(&[DESTINATION])),
    ] {
        let state = h.drive.snapshot();
        let reply = h.memory.read(0x1c00_0000 | REPLY, 16).unwrap().to_vec();
        assert!(matches!(
            h.call(sid, function, &input),
            Err(HleError::UnsupportedCall { .. })
        ));
        assert_eq!(h.drive.snapshot(), state);
        assert_eq!(h.memory.read(0x1c00_0000 | REPLY, 16).unwrap(), reply);
    }
    let clock = [0, 0x56, 0x34, 0x12, 0, 0x29, 0x02, 0x24];
    let profile = DriveProfile {
        disc_type: Some(0x14),
        rtc: Some(clock),
        ..DriveProfile::default()
    };
    let mut h = Harness::new(profile, true);
    h.init();
    assert_eq!(h.scalar(cdvd_hle::SCMD, 3, &[]), 0x14);
    let (reply, _) = h.call(cdvd_hle::SCMD, 1, &[]).unwrap();
    assert_eq!(&reply[4..12], clock);
    assert_eq!(word(&reply, 0), 1);
}

#[test]
fn search_variants_return_actual_extent_size_flags_date_via_extra_dma_only() {
    for size in [0x124, 0x128, 0x12c] {
        let mut h = Harness::new(DriveProfile::default(), true);
        h.init();
        h.memory.load(DESTINATION, &[0xa5; 64]).unwrap();
        let mut packet = vec![0; size];
        let path = b"cdrom0:\\data.bin;1\0";
        let path_at = if size == 0x124 { 32 } else { 36 };
        packet[path_at..path_at + path.len()].copy_from_slice(path);
        put(&mut packet, path_at + 256, DESTINATION | 0x8000_0000);
        let (reply, transfers) = h.call(cdvd_hle::SEARCH, 0, &packet).unwrap();
        assert_eq!(word(&reply, 0), 1);
        assert_eq!(transfers.len(), 1);
        assert_eq!(transfers[0].destination, DESTINATION);
        let metadata = dma_bytes(&transfers[0]);
        assert_eq!(metadata.len(), if size == 0x124 { 32 } else { 36 });
        assert_eq!((word(metadata, 0), word(metadata, 4)), (24, 5000));
        assert_eq!(&metadata[8..18], b"DATA.BIN;1");
        assert_eq!(&metadata[24..32], &[1, 15, 14, 13, 29, 2, 0xe8, 7]);
        if size != 0x124 {
            assert_eq!(word(metadata, 32), 1);
        }
        assert_eq!(h.memory.read(DESTINATION, 64).unwrap(), &[0xa5; 64]);
        h.complete(cdvd_hle::SEARCH);
        packet[path_at..path_at + 256].fill(0);
        packet[path_at..path_at + 8].copy_from_slice(b"MISSING\0");
        packet[..32].fill(0x5a);
        let (reply, transfers) = h.call(cdvd_hle::SEARCH, 0, &packet).unwrap();
        assert_eq!(word(&reply, 0), 0);
        assert_eq!(&dma_bytes(&transfers[0])[..32], &[0x5a; 32]);
    }
}

#[test]
fn large_aligned_read_is_a_bounded_stream_plan_and_stays_busy_until_real_completion() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    h.reads.borrow_mut().clear();
    h.memory.load(DESTINATION, &[0xcc; 32]).unwrap();
    h.memory.load(REMAINDER, &[0xbb; 144]).unwrap();
    h.memory.load(POSITION, &[0xaa; 16]).unwrap();
    let request = words(&[40, 20, DESTINATION, 0, REMAINDER, POSITION]);
    let (reply, transfers) = h.call(cdvd_hle::NCMD, 1, &request).unwrap();
    assert_eq!(word(&reply, 0), 40960);
    assert_eq!(transfers.len(), 3);
    assert!(matches!(
        transfers[0].source,
        DmaSource::DiscRange {
            offset: 81920,
            length: 40960
        }
    ));
    assert_eq!(transfers[0].destination, DESTINATION);
    assert_eq!(dma_bytes(&transfers[1]).len(), 144);
    assert_eq!(word(dma_bytes(&transfers[1]), 0), 0);
    assert_eq!(word(dma_bytes(&transfers[1]), 4), 0);
    assert_eq!(dma_bytes(&transfers[2]), 40960u32.to_le_bytes());
    assert!(
        h.reads.borrow().is_empty(),
        "aligned reads must not eagerly buffer the asset"
    );
    assert_eq!(h.memory.read(DESTINATION, 32).unwrap(), &[0xcc; 32]);
    assert_eq!(h.memory.read(REMAINDER, 144).unwrap(), &[0xbb; 144]);
    assert_eq!(h.memory.read(POSITION, 16).unwrap(), &[0xaa; 16]);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 6);
    assert_eq!(h.scalar(cdvd_hle::READY, 0, &[1]), 6);
    assert!(h.drive.snapshot().pending);
    assert_eq!(h.drive.snapshot().read_bytes, 0);
    assert!(matches!(
        h.call(cdvd_hle::NCMD, 7, &[]),
        Err(HleError::UnsupportedCall { .. })
    ));
    assert!(matches!(
        h.call(cdvd_hle::SCMD, 0x17, &[]),
        Err(HleError::UnsupportedCall { .. })
    ));
    h.complete(cdvd_hle::NCMD);
    assert!(!h.drive.snapshot().pending);
    assert_eq!(h.drive.snapshot().read_bytes, 40960);
    assert_eq!(h.drive.snapshot().current_lsn, 60);
    assert_eq!(h.scalar(cdvd_hle::READY, 0, &[1]), 2);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 0x0a);
}

#[test]
fn read_iop_mem_writes_the_iop_alias_and_only_sends_position_to_the_ee() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    h.memory.fill(0x10_0000, 4096, 0xab).unwrap();
    let request = words(&[24, 2, 0xa010_0000, 0, u32::MAX, POSITION]);
    let (reply, transfers) = h.call(cdvd_hle::NCMD, 13, &request).unwrap();
    assert_eq!(word(&reply, 0), 4096);
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0].destination, POSITION);
    assert_eq!(dma_bytes(&transfers[0]), 4096u32.to_le_bytes());
    assert_eq!(
        h.memory.read(0x1c10_0000, 4096).unwrap(),
        &image()[24 * 2048..26 * 2048]
    );
    assert_eq!(h.memory.read(0x10_0000, 4096).unwrap(), &[0xab; 4096]);
    assert!(h.drive.snapshot().pending);
    assert_eq!(h.drive.snapshot().read_bytes, 0);
    h.complete(cdvd_hle::NCMD);
    assert!(!h.drive.snapshot().pending);
    assert_eq!(h.drive.snapshot().read_bytes, 4096);
    assert_eq!(h.drive.snapshot().current_lsn, 26);
}

#[test]
fn read_iop_mem_rejects_mirror_crossings_and_never_commits_partial_reads() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    let invalid = words(&[24, 2, 0x1f_f800, 0, 0, POSITION]);
    assert!(matches!(
        h.call(cdvd_hle::NCMD, 13, &invalid),
        Err(HleError::Invalid { .. })
    ));
    let raw = words(&[24, 1, 0x10_0000, 1 << 16, 0, POSITION]);
    assert!(matches!(
        h.call(cdvd_hle::NCMD, 13, &raw),
        Err(HleError::UnsupportedCall { function: 13, .. })
    ));
    h.memory.fill(0x1c10_0000, 4096, 0xab).unwrap();
    *h.fail.borrow_mut() = Some(25);
    let request = words(&[24, 2, 0x10_0000, 0, 0, POSITION]);
    let (reply, transfers) = h.call(cdvd_hle::NCMD, 13, &request).unwrap();
    assert_eq!(word(&reply, 0), 0);
    assert_eq!(dma_bytes(&transfers[0]), 0u32.to_le_bytes());
    assert_eq!(h.drive.snapshot().error, 0x30);
    assert_eq!(h.memory.read(0x1c10_0000, 4096).unwrap(), &[0xab; 4096]);
    h.complete(cdvd_hle::NCMD);
    assert!(!h.drive.snapshot().pending);
    assert_eq!(h.drive.snapshot().read_bytes, 0);
}

#[test]
fn unaligned_read_boundaries_match_every_destination_lane_for_both_sdk_layouts() {
    let image = image();
    for (version, alignment) in [(0x104, 16usize), (0x105, 64)] {
        let mut h = Harness::new(
            DriveProfile {
                cdvdfsv_version: version,
                ..DriveProfile::default()
            },
            true,
        );
        h.init();
        for lane in 0..alignment {
            h.reads.borrow_mut().clear();
            let address = DESTINATION + lane as u32;
            let request = words(&[40, 2, address | 0x8000_0000, 0, REMAINDER, POSITION]);
            let (reply, transfers) = h.call(cdvd_hle::NCMD, 1, &request).unwrap();
            assert_eq!(word(&reply, 0), 4096);
            let metadata = dma_bytes(&transfers[1]);
            assert_eq!(metadata.len(), 16 + alignment * 2);
            let prefix = (alignment - lane) % alignment;
            let suffix = lane;
            assert_eq!(
                (word(metadata, 0), word(metadata, 4)),
                (prefix as u32, suffix as u32)
            );
            assert_eq!(word(metadata, 8), address | 0x8000_0000);
            assert_eq!(
                word(metadata, 12),
                (address | 0x8000_0000) + 4096 - suffix as u32
            );
            assert_eq!(
                &metadata[16..16 + prefix],
                &image[40 * 2048..40 * 2048 + prefix]
            );
            assert_eq!(
                &metadata[16 + alignment..16 + alignment + suffix],
                &image[42 * 2048 - suffix..42 * 2048]
            );
            assert_eq!(transfers[0].destination, address + prefix as u32);
            assert!(
                matches!(transfers[0].source, DmaSource::DiscRange { offset, length } if offset == 40 * 2048 + prefix as u64 && length == 4096 - prefix as u32 - suffix as u32)
            );
            assert!(
                h.reads.borrow().len() <= 2,
                "only small boundary sectors may be resident"
            );
            h.complete(cdvd_hle::NCMD);
        }
    }
}

#[test]
fn no_disc_and_invalid_lsn_return_real_errors_and_zero_boundary_counts_without_data() {
    for mounted in [false, true] {
        let mut h = Harness::new(DriveProfile::default(), mounted);
        h.init();
        for (lsn, count, expected) in if mounted {
            vec![(96, 1, 0x20), (40, 0, 0x21), (u32::MAX, 1, 0x20)]
        } else {
            vec![(40, 1, 0x12)]
        } {
            let (reply, transfers) = h
                .call(
                    cdvd_hle::NCMD,
                    1,
                    &words(&[lsn, count, DESTINATION, 0, REMAINDER, POSITION]),
                )
                .unwrap();
            assert_eq!(word(&reply, 0), 0);
            assert_eq!(transfers.len(), 2);
            assert!(dma_bytes(&transfers[0]).iter().all(|&byte| byte == 0));
            assert_eq!(dma_bytes(&transfers[1]), [0; 4]);
            assert!(!h.drive.snapshot().pending);
            assert_eq!(h.drive.snapshot().read_bytes, 0);
            assert_eq!(h.scalar(cdvd_hle::SCMD, 4, &[]), expected);
            h.complete(cdvd_hle::NCMD);
        }
    }
}

#[test]
fn malformed_or_unsupported_requests_preserve_reply_drive_and_dma_queue() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    let valid = [40, 1, DESTINATION, 0, REMAINDER, POSITION];
    let mut requests = vec![
        (cdvd_hle::NCMD, 1, vec![0; 23]),
        (cdvd_hle::INIT, 0, words(&[99])),
        (cdvd_hle::NCMD, 2, words(&valid)),
    ];
    for (offset, value) in [
        (1, u32::MAX),
        (2, 0x01ff_fffc),
        (3, 1 << 16),
        (4, REMAINDER + 1),
        (5, 0x01ff_fff0 + 4),
    ] {
        let mut request = valid;
        request[offset] = value;
        requests.push((cdvd_hle::NCMD, 1, words(&request)));
    }
    let mut path = vec![0; 0x12c];
    put(&mut path, 0x124, DESTINATION);
    put(&mut path, 0x128, 1);
    requests.push((cdvd_hle::SEARCH, 0, path));
    for (sid, function, request) in requests {
        let before = h.drive.snapshot();
        let reply = h.memory.read(0x1c00_0000 | REPLY, 16).unwrap().to_vec();
        assert!(
            h.call(sid, function, &request).is_err(),
            "sid={sid:08x},fn={function}"
        );
        assert_eq!(h.drive.snapshot(), before);
        assert_eq!(h.memory.read(0x1c00_0000 | REPLY, 16).unwrap(), reply);
        assert!(
            h.services
                .iter_mut()
                .find(|entry| entry.0 == sid)
                .unwrap()
                .2
                .take_extra_dma()
                .is_empty()
        );
    }
}

#[test]
fn backend_media_failure_does_not_fabricate_read_data_or_a_successful_completion() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    *h.fail.borrow_mut() = Some(40);
    let (reply, transfers) = h
        .call(
            cdvd_hle::NCMD,
            1,
            &words(&[40, 1, DESTINATION + 1, 0, REMAINDER, POSITION]),
        )
        .unwrap();
    assert_eq!(word(&reply, 0), 0);
    assert_eq!(transfers.len(), 2);
    assert!(dma_bytes(&transfers[0]).iter().all(|&byte| byte == 0));
    assert_eq!(h.scalar(cdvd_hle::SCMD, 4, &[]), 0x30);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 0x20);
    h.complete(cdvd_hle::NCMD);
    assert_eq!(h.drive.snapshot().read_bytes, 0);
    assert!(!h.drive.snapshot().pending);
}

#[test]
fn tray_change_latch_and_control_commands_have_stateful_effects() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    assert_eq!(h.scalar(cdvd_hle::SCMD, 5, &[0]), 1);
    assert!(h.drive.snapshot().tray_open);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 1);
    assert_eq!(h.scalar(cdvd_hle::READY, 0, &[1]), 6);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 3, &[]), 0);
    let (reply, _) = h.call(cdvd_hle::SCMD, 5, &words(&[2])).unwrap();
    assert_eq!(word(&reply, 4), 1);
    h.complete(cdvd_hle::SCMD);
    let (reply, _) = h.call(cdvd_hle::SCMD, 5, &words(&[2])).unwrap();
    assert_eq!(word(&reply, 4), 0);
    h.complete(cdvd_hle::SCMD);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 5, &[1]), 1);
    assert!(!h.drive.snapshot().tray_open);
    let (reply, _) = h.call(cdvd_hle::NCMD, 5, &words(&[43])).unwrap();
    assert_eq!(word(&reply, 0), 1);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 0x12);
    h.complete(cdvd_hle::NCMD);
    assert_eq!(h.drive.snapshot().current_lsn, 43);
    assert_eq!(h.scalar(cdvd_hle::NCMD, 7, &[]), 1);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 0);
    assert_eq!(h.scalar(cdvd_hle::NCMD, 6, &[]), 1);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 2);
    assert_eq!(h.scalar(cdvd_hle::NCMD, 8, &[]), 1);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x0c, &[]), 0x0a);
}

/// Sectors 16 onwards as given; every other sector reads as zeros.
struct Descriptors {
    sectors: u64,
    from_16: Vec<&'static [u8]>,
    reads: Vec<u32>,
}
impl Disc for Descriptors {
    fn sector_count(&self) -> Option<u64> {
        Some(self.sectors)
    }
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        self.reads.push(lba);
        out.fill(0);
        if let Some(identifier) = (lba as usize)
            .checked_sub(16)
            .and_then(|i| self.from_16.get(i))
        {
            out[1..6].copy_from_slice(identifier);
        }
        Ok(())
    }
}

#[test]
fn a_udf_bridge_or_more_sectors_than_a_cd_is_a_dvd_and_anything_else_a_cd() {
    let mut udf = Descriptors {
        sectors: 200_000,
        from_16: vec![b"CD001", b"CD001", b"BEA01", b"NSR02", b"TEA01"],
        reads: Vec::new(),
    };
    assert_eq!(
        cdvd_hle::infer_disc_type(&mut udf),
        Ok(cdvd_hle::DISC_PS2_DVD)
    );
    assert_eq!(udf.reads, [16, 17, 18, 19]);

    let mut iso_only = Descriptors {
        sectors: 200_000,
        from_16: vec![b"CD001", b"CD001"],
        reads: Vec::new(),
    };
    assert_eq!(
        cdvd_hle::infer_disc_type(&mut iso_only),
        Ok(cdvd_hle::DISC_PS2_CD)
    );
    assert_eq!(
        iso_only.reads,
        [16, 17, 18],
        "the first sector that is no descriptor ends the search"
    );

    let mut large = Descriptors {
        sectors: 1_315_408,
        from_16: vec![b"CD001"],
        reads: Vec::new(),
    };
    assert_eq!(
        cdvd_hle::infer_disc_type(&mut large),
        Ok(cdvd_hle::DISC_PS2_DVD)
    );
    assert!(large.reads.is_empty(), "the size alone decides");

    let mut tiny = Descriptors {
        sectors: 17,
        from_16: vec![b"CD001"],
        reads: Vec::new(),
    };
    assert_eq!(
        cdvd_hle::infer_disc_type(&mut tiny),
        Ok(cdvd_hle::DISC_PS2_CD)
    );
    assert_eq!(tiny.reads, [16], "no read past the image");
}

#[test]
fn the_drive_clock_is_japan_time_in_bcd() {
    // 2026-10-31 16:00:00 UTC is 1 November, 01:00 in Japan.
    assert_eq!(
        cdvd_hle::rtc_from_unix(1_793_462_400),
        [0, 0x00, 0x00, 0x01, 0, 0x01, 0x11, 0x26]
    );
    // A leap day, a second before midnight in Japan.
    assert_eq!(
        cdvd_hle::rtc_from_unix(951_836_399),
        [0, 0x59, 0x59, 0x23, 0, 0x29, 0x02, 0x00]
    );
    // The new year comes nine hours earlier than in UTC.
    assert_eq!(
        cdvd_hle::rtc_from_unix(946_652_400),
        [0, 0, 0, 0, 0, 0x01, 0x01, 0x00]
    );
    assert_eq!(
        cdvd_hle::rtc_from_unix(0),
        [0, 0, 0, 0x09, 0, 0x01, 0x01, 0x70]
    );
}

#[test]
fn power_off_server_arms_the_notification_and_nothing_else() {
    // Older libcdvd binds CD_SERVER_POFF (0x80000596) while it initialises and calls function 1 once;
    // the bind loops until some server answers, so a missing one hangs the game before any module loads.
    let mut h = Harness::new(DriveProfile::default(), true);
    assert_eq!(h.scalar(cdvd_hle::POFF, 1, &[]), 1);
    assert!(
        h.call(cdvd_hle::POFF, 0, &[]).is_err(),
        "only function 1 exists"
    );
}

#[test]
fn the_cd_stream_buffers_a_ring_and_reads_from_its_own_position() {
    const INIT: u32 = 5;
    const START: u32 = 1;
    const READ: u32 = 2;
    const STOP: u32 = 3;
    const SEEK: u32 = 4;
    const STAT: u32 = 6;
    const PAUSE: u32 = 7;
    const RESUME: u32 = 8;
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    // sceCdStream(lbn, sectors, buffer, command, mode)
    let stream = |h: &mut Harness, lbn, sectors, command| {
        let (reply, extras) = h
            .call(
                cdvd_hle::NCMD,
                9,
                &words(&[lbn, sectors, DESTINATION, command, 0]),
            )
            .unwrap();
        h.complete(cdvd_hle::NCMD);
        (word(&reply, 0), extras)
    };
    // Nothing runs before sceCdStInit and sceCdStStart: a read gets nothing.
    assert_eq!(stream(&mut h, 8, 4, INIT).0, 1);
    assert_eq!(stream(&mut h, 0, 0, STAT).0, 0);
    let (count, extras) = stream(&mut h, 0, 5, READ);
    assert_eq!((count, extras.len()), (0, 0));
    // Started at sector 40, the ring holds its eight sectors.
    assert_eq!(stream(&mut h, 40, 0, START).0, 1);
    assert_eq!(stream(&mut h, 0, 0, STAT).0, 8);
    let (count, extras) = stream(&mut h, 0, 5, READ);
    assert_eq!(count, 5);
    assert_eq!(extras.len(), 1);
    assert_eq!(extras[0].destination, DESTINATION);
    assert!(matches!(
        extras[0].source,
        DmaSource::DiscRange {
            offset: 81920,
            length: 10240
        }
    ));
    // A bigger request is cut to the ring, and the next one goes on from where this ended.
    let (count, extras) = stream(&mut h, 0, 100, READ);
    assert_eq!(count, 8);
    assert!(matches!(
        extras[0].source,
        DmaSource::DiscRange {
            offset: 92160,
            length: 16384
        }
    ));
    // Paused, it gives nothing and has nothing; resumed, it carries on.
    assert_eq!(stream(&mut h, 0, 0, PAUSE).0, 1);
    assert_eq!(stream(&mut h, 0, 0, STAT).0, 0);
    assert_eq!(stream(&mut h, 0, 4, READ).0, 0);
    assert_eq!(stream(&mut h, 0, 0, RESUME).0, 1);
    // Seeking moves the position; the disc ends at sector 96.
    assert_eq!(stream(&mut h, 90, 0, SEEK).0, 1);
    assert_eq!(stream(&mut h, 0, 0, STAT).0, 6);
    assert_eq!(stream(&mut h, 0, 10, READ).0, 6);
    assert_eq!(stream(&mut h, 0, 10, READ).0, 0, "the end of the disc");
    assert_eq!(h.drive.stream().position, 96);
    // Stopped, it is as before; a start past the disc fails with the position error.
    assert_eq!(stream(&mut h, 0, 0, STOP).0, 1);
    assert_eq!(stream(&mut h, 0, 4, READ).0, 0);
    assert_eq!(stream(&mut h, 96, 0, START).0, 0);
    assert_eq!(h.drive.snapshot().error, 0x20);
    assert!(!h.drive.stream().started);
}

#[test]
fn break_ends_what_the_drive_does_and_leaves_the_abort_error() {
    let mut h = Harness::new(DriveProfile::default(), true);
    h.init();
    assert_eq!(h.scalar(cdvd_hle::SCMD, 0x16, &[]), 1);
    assert_eq!(h.drive.snapshot().error, 1);
    assert_eq!(h.scalar(cdvd_hle::SCMD, 4, &[]), 1, "sceCdGetError: ABRT");
    assert_eq!(h.drive.snapshot().status, 0x0a);
}
