use ps2::disc_fs::{Disc, DiscError, DiscFs, FileEntry, Sector};
use std::{cell::RefCell, rc::Rc};

const BLOCK: usize = 2048;
const SECTORS: usize = 96;
const ROOT: usize = 20;
const CHILD: usize = 22;

fn both16(out: &mut [u8], value: u16) {
    out[..2].copy_from_slice(&value.to_le_bytes());
    out[2..4].copy_from_slice(&value.to_be_bytes());
}
fn both32(out: &mut [u8], value: u32) {
    out[..4].copy_from_slice(&value.to_le_bytes());
    out[4..8].copy_from_slice(&value.to_be_bytes());
}
fn record(name: &[u8], extent: usize, size: usize, directory: bool) -> Vec<u8> {
    let mut bytes = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    bytes[0] = bytes.len() as u8;
    both32(&mut bytes[2..10], extent as u32);
    both32(&mut bytes[10..18], size as u32);
    bytes[25] = if directory { 2 } else { 0 };
    both16(&mut bytes[28..32], 1);
    bytes[32] = name.len() as u8;
    bytes[33..33 + name.len()].copy_from_slice(name);
    bytes
}
fn records(image: &mut [u8], sector: usize, entries: &[Vec<u8>]) {
    let mut at = sector * BLOCK;
    image[at..at + BLOCK].fill(0);
    for entry in entries {
        image[at..at + entry.len()].copy_from_slice(entry);
        at += entry.len();
    }
}
fn path_table(big: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (name, extent, parent) in [(b"\0".as_slice(), 20u32, 1u16), (b"ASSETS", 22, 1)] {
        bytes.push(name.len() as u8);
        bytes.push(0);
        bytes.extend_from_slice(&if big {
            extent.to_be_bytes()
        } else {
            extent.to_le_bytes()
        });
        bytes.extend_from_slice(&if big {
            parent.to_be_bytes()
        } else {
            parent.to_le_bytes()
        });
        bytes.extend_from_slice(name);
        if name.len() % 2 != 0 {
            bytes.push(0);
        }
    }
    bytes
}
fn image() -> Vec<u8> {
    let mut bytes = vec![0; SECTORS * BLOCK];
    let pvd = &mut bytes[16 * BLOCK..17 * BLOCK];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[881] = 1;
    both32(&mut pvd[80..88], SECTORS as u32);
    both16(&mut pvd[120..124], 1);
    both16(&mut pvd[124..128], 1);
    both16(&mut pvd[128..132], BLOCK as u16);
    both32(&mut pvd[132..140], path_table(false).len() as u32);
    pvd[140..144].copy_from_slice(&18u32.to_le_bytes());
    pvd[148..152].copy_from_slice(&19u32.to_be_bytes());
    pvd[156..190].copy_from_slice(&record(&[0], ROOT, BLOCK * 2, true));
    bytes[17 * BLOCK] = 255;
    bytes[17 * BLOCK + 1..17 * BLOCK + 6].copy_from_slice(b"CD001");
    bytes[17 * BLOCK + 6] = 1;
    let l = path_table(false);
    let m = path_table(true);
    bytes[18 * BLOCK..18 * BLOCK + l.len()].copy_from_slice(&l);
    bytes[19 * BLOCK..19 * BLOCK + m.len()].copy_from_slice(&m);
    records(
        &mut bytes,
        ROOT,
        &[
            record(&[0], ROOT, BLOCK * 2, true),
            record(&[1], ROOT, BLOCK * 2, true),
            record(b"SYSTEM.CNF;1", 23, 4, false),
            record(b"A.BIN;1", 24, 5000, false),
            record(b"A.BIN;2", 27, 13, false),
            record(b"EMPTY;1", 0, 0, false),
            record(b"ASSETS", CHILD, BLOCK, true),
        ],
    );
    records(
        &mut bytes,
        ROOT + 1,
        &[record(b"EXTRA.DAT;1", 28, 3, false)],
    );
    records(
        &mut bytes,
        CHILD,
        &[
            record(&[0], CHILD, BLOCK, true),
            record(&[1], ROOT, BLOCK * 2, true),
            record(b"MODULE.IRX;1", 30, 3000, false),
        ],
    );
    bytes[23 * BLOCK..23 * BLOCK + 4].copy_from_slice(b"CNF\n");
    for index in 0..5000 {
        bytes[24 * BLOCK + index] = (index % 251) as u8;
    }
    bytes[27 * BLOCK..27 * BLOCK + 13].copy_from_slice(b"newer version");
    bytes[28 * BLOCK..28 * BLOCK + 3].copy_from_slice(b"end");
    bytes[30 * BLOCK..30 * BLOCK + 3000].fill(0x5a);
    bytes
}

struct ImageDisc {
    bytes: Vec<u8>,
    reads: Rc<RefCell<Vec<u32>>>,
    fail: Rc<RefCell<Option<u32>>>,
}
impl Disc for ImageDisc {
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        self.reads.borrow_mut().push(lba);
        if *self.fail.borrow() == Some(lba) {
            return Err(DiscError::Backend("injected media failure".into()));
        }
        let start = lba as usize * BLOCK;
        let data = self
            .bytes
            .get(start..start + BLOCK)
            .ok_or_else(|| DiscError::Backend("missing sector".into()))?;
        out.copy_from_slice(data);
        Ok(())
    }
    fn sector_count(&self) -> Option<u64> {
        Some((self.bytes.len() / BLOCK) as u64)
    }
}
type Mounted = (DiscFs, Rc<RefCell<Vec<u32>>>, Rc<RefCell<Option<u32>>>);
fn mount(bytes: Vec<u8>) -> Result<Mounted, DiscError> {
    let reads = Rc::new(RefCell::new(Vec::new()));
    let fail = Rc::new(RefCell::new(None));
    let fs = DiscFs::new(Box::new(ImageDisc {
        bytes,
        reads: reads.clone(),
        fail: fail.clone(),
    }))?;
    Ok((fs, reads, fail))
}

#[test]
fn mounts_with_bounded_metadata_reads_and_walks_the_complete_primary_tree() {
    let (mut fs, reads, _) = mount(image()).unwrap();
    assert_eq!(fs.volume_sectors(), 96);
    assert_eq!((fs.root().extent, fs.root().size), (20, 4096));
    assert!(reads.borrow().iter().all(|lba| (16..=21).contains(lba)));
    let module = fs.find("CDROM0:\\assets\\module.irx;1").unwrap();
    assert_eq!(
        (module.extent, module.size, module.is_directory),
        (30, 3000, false)
    );
    assert_eq!(
        fs.read_file("assets/module.irx", 4096).unwrap(),
        vec![0x5a; 3000]
    );
    assert_eq!(fs.read_file("EXTRA.DAT", 3).unwrap(), b"end");
    let root = fs.read_dir("cdrom:\\").unwrap();
    assert_eq!(root.len(), 6);
    assert!(
        root.iter()
            .any(|entry| entry.name == "ASSETS" && entry.is_directory)
    );
    assert!(root.iter().all(|entry| !entry.name.is_empty()));
}

#[test]
fn directory_data_length_can_end_in_the_last_allocated_sector() {
    let mut bytes = image();
    let length = (BLOCK + record(b"EXTRA.DAT;1", 28, 3, false).len()) as u32;
    for offset in [
        16 * BLOCK + 156 + 10,
        ROOT * BLOCK + 10,
        ROOT * BLOCK + 34 + 10,
        CHILD * BLOCK + 34 + 10,
    ] {
        both32(&mut bytes[offset..offset + 8], length);
    }
    let (mut fs, reads, _) = mount(bytes).unwrap();
    assert_eq!(fs.read_dir("/").unwrap().len(), 6);
    assert_eq!(fs.read_file("EXTRA.DAT", 3).unwrap(), b"end");
    assert_eq!(fs.find("ASSETS/MODULE.IRX").unwrap().size, 3000);
    assert!(!reads.borrow().contains(&29));
}

#[test]
fn explicit_versions_are_exact_and_unversioned_lookup_selects_highest_version() {
    let (mut fs, _, _) = mount(image()).unwrap();
    assert_eq!(fs.read_file("a.bin", 13).unwrap(), b"newer version");
    assert_eq!(fs.find("A.BIN;1").unwrap().size, 5000);
    assert!(matches!(fs.find("A.BIN;3"), Err(DiscError::NotFound(_))));
    assert_eq!(fs.find("a.bin;00001").unwrap().size, 5000);
    assert_eq!(fs.find("/ASSETS/.././a.bin;2").unwrap().extent, 27);
    assert_eq!(fs.find("/").unwrap(), fs.root().clone());
    assert_eq!(fs.find("A.BIN/.."), Err(DiscError::NotDirectory));
    assert_eq!(fs.find("A.BIN/."), Err(DiscError::NotDirectory));
}

#[test]
fn range_reads_cross_sectors_stop_at_eof_and_do_not_touch_the_output_tail() {
    let (mut fs, reads, _) = mount(image()).unwrap();
    let entry = fs.find("A.BIN;1").unwrap();
    reads.borrow_mut().clear();
    let mut output = [0xcc; 4096];
    assert_eq!(fs.read_at(&entry, 2039, &mut output).unwrap(), 2961);
    assert_eq!(
        &output[..2961],
        &(2039..5000).map(|i| (i % 251) as u8).collect::<Vec<_>>()
    );
    assert!(output[2961..].iter().all(|&byte| byte == 0xcc));
    assert_eq!(*reads.borrow(), [24, 25, 26]);
    reads.borrow_mut().clear();
    assert_eq!(fs.read_at(&entry, 5000, &mut output).unwrap(), 0);
    assert_eq!(fs.read_at(&entry, u64::MAX, &mut output).unwrap(), 0);
    assert_eq!(fs.read_at(&entry, 0, &mut []).unwrap(), 0);
    assert!(reads.borrow().is_empty());
}

#[test]
fn empty_files_and_caller_limits_never_read_file_payload_unnecessarily() {
    let (mut fs, reads, _) = mount(image()).unwrap();
    assert!(fs.read_file("EMPTY", 0).unwrap().is_empty());
    reads.borrow_mut().clear();
    assert!(matches!(
        fs.read_file("A.BIN;1", 4999),
        Err(DiscError::Limit(_))
    ));
    assert!(!reads.borrow().iter().any(|lba| (24..=26).contains(lba)));
    assert!(matches!(
        fs.read_file("ASSETS", 4096),
        Err(DiscError::IsDirectory)
    ));
    assert!(matches!(fs.read_dir("A.BIN"), Err(DiscError::NotDirectory)));
}

#[test]
fn raw_sector_reads_are_separate_from_file_bounds_and_report_media_failure() {
    let (mut fs, reads, fail) = mount(image()).unwrap();
    let mut sector = [0xcc; BLOCK];
    fs.read_sector(0, &mut sector).unwrap();
    assert_eq!(sector, [0; BLOCK]);
    reads.borrow_mut().clear();
    assert!(fs.read_sector(96, &mut sector).is_err());
    assert!(fs.read_sector(u32::MAX, &mut sector).is_err());
    assert!(reads.borrow().is_empty());
    *fail.borrow_mut() = Some(50);
    sector.fill(0xcc);
    assert_eq!(
        fs.read_sector(50, &mut sector),
        Err(DiscError::Backend("injected media failure".into()))
    );
    assert_eq!(sector, [0xcc; BLOCK]);
}

#[test]
fn forged_or_overflowing_entries_cannot_read_outside_the_mounted_volume() {
    let (mut fs, reads, _) = mount(image()).unwrap();
    reads.borrow_mut().clear();
    for (extent, size) in [(u32::MAX, 0), (95, 2049), (96, 1), (1, u32::MAX)] {
        let entry = FileEntry {
            name: "forged".into(),
            extent,
            size,
            is_directory: false,
            recording_date: [0; 7],
            flags: 0,
        };
        assert!(fs.read_at(&entry, 0, &mut [0; 16]).is_err());
    }
    assert!(reads.borrow().is_empty());
    let directory = fs.root().clone();
    assert_eq!(
        fs.read_at(&directory, 0, &mut [0; 16]),
        Err(DiscError::IsDirectory)
    );
}

#[test]
fn recording_date_and_flags_come_from_the_actual_directory_record() {
    let mut bytes = image();
    let name = b"A.BIN;1";
    let name_at = bytes.windows(name.len()).position(|w| w == name).unwrap();
    let record_at = name_at - 33;
    let date = [126, 10, 30, 11, 49, 37, 0xfc];
    bytes[record_at + 18..record_at + 25].copy_from_slice(&date);
    bytes[record_at + 25] = 1; // Hidden, ordinary file; not the directory flag.
    let (mut fs, _, _) = mount(bytes).unwrap();
    let file = fs.find("A.BIN;1").unwrap();
    assert_eq!(file.recording_date, date);
    assert_eq!(file.flags, 1);
    assert!(!file.is_directory);
    assert_eq!(fs.root().flags, 2);
}

#[test]
fn descriptor_signatures_endian_copies_and_real_capacity_are_validated() {
    for offset in [
        16 * BLOCK + 1,
        16 * BLOCK + 6,
        17 * BLOCK + 6,
        16 * BLOCK + 84,
        16 * BLOCK + 130,
    ] {
        let mut bytes = image();
        bytes[offset] ^= 1;
        assert!(mount(bytes).is_err(), "offset{offset}");
    }
    let mut bytes = image();
    both32(&mut bytes[16 * BLOCK + 80..16 * BLOCK + 88], 97);
    assert!(matches!(mount(bytes), Err(DiscError::Invalid(_))));
    let mut bytes = image();
    both16(&mut bytes[16 * BLOCK + 120..16 * BLOCK + 124], 2);
    assert!(matches!(mount(bytes), Err(DiscError::Unsupported(_))));
    let mut bytes = image();
    bytes[16 * BLOCK + 881] = 2;
    assert!(matches!(mount(bytes), Err(DiscError::Unsupported(_))));
}

#[test]
fn path_table_copies_parents_names_and_ranges_must_be_consistent() {
    for offset in [
        19 * BLOCK + 5,
        19 * BLOCK + 10 + 7,
        18 * BLOCK + 9,
        18 * BLOCK + 18,
    ] {
        let mut bytes = image();
        bytes[offset] ^= 1;
        assert!(mount(bytes).is_err(), "offset{offset}");
    }
    let mut bytes = image();
    bytes[16 * BLOCK + 140..16 * BLOCK + 144].copy_from_slice(&96u32.to_le_bytes());
    assert!(mount(bytes).is_err());
    let mut bytes = image();
    both32(
        &mut bytes[16 * BLOCK + 132..16 * BLOCK + 140],
        1024 * 1024 + 1,
    );
    assert!(matches!(mount(bytes), Err(DiscError::Limit(_))));
}

#[test]
fn optional_path_table_copies_are_checked_instead_of_silently_ignored() {
    let mut bytes = image();
    let l = path_table(false);
    let m = path_table(true);
    bytes[32 * BLOCK..32 * BLOCK + l.len()].copy_from_slice(&l);
    bytes[33 * BLOCK..33 * BLOCK + m.len()].copy_from_slice(&m);
    bytes[16 * BLOCK + 144..16 * BLOCK + 148].copy_from_slice(&32u32.to_le_bytes());
    bytes[16 * BLOCK + 152..16 * BLOCK + 156].copy_from_slice(&33u32.to_be_bytes());
    assert!(mount(bytes.clone()).is_ok());
    bytes[33 * BLOCK + 18] ^= 1;
    assert!(matches!(mount(bytes), Err(DiscError::Invalid(_))));
}

#[test]
fn multi_extent_interleave_attributes_and_other_volume_are_explicitly_unsupported() {
    for (offset, value) in [(25, 0x80), (26, 1), (27, 1), (1, 1), (25, 4)] {
        let mut bytes = image();
        let at = ROOT * BLOCK + 68;
        bytes[at + offset] = value;
        assert!(matches!(mount(bytes), Err(DiscError::Unsupported(_))));
    }
    let mut bytes = image();
    both16(
        &mut bytes[ROOT * BLOCK + 68 + 28..ROOT * BLOCK + 68 + 32],
        2,
    );
    assert!(matches!(mount(bytes), Err(DiscError::Unsupported(_))));
}

#[test]
fn directory_self_records_padding_endian_and_sector_boundaries_are_checked() {
    for offset in [
        ROOT * BLOCK + 14,
        ROOT * BLOCK + 33,
        ROOT * BLOCK + 34 + 2,
        ROOT * BLOCK + 68 + 30,
    ] {
        let mut bytes = image();
        bytes[offset] ^= 1;
        assert!(mount(bytes).is_err(), "offset{offset}");
    }
    let mut bytes = image();
    bytes[(ROOT + 1) * BLOCK - 1] = 1;
    assert!(mount(bytes).is_err());
    let mut bytes = image();
    records(
        &mut bytes,
        ROOT,
        &[
            record(&[0], ROOT, BLOCK * 2, true),
            record(&[1], ROOT, BLOCK * 2, true),
        ],
    );
    let crossing = ROOT * BLOCK + BLOCK - 2;
    bytes[crossing] = 40;
    assert!(mount(bytes).is_err());
}

#[test]
fn child_directory_self_record_and_file_end_are_validated_when_accessed() {
    let mut bytes = image();
    both32(&mut bytes[CHILD * BLOCK + 10..CHILD * BLOCK + 18], 4096);
    let (mut fs, _, _) = mount(bytes).unwrap();
    assert!(matches!(fs.read_dir("ASSETS"), Err(DiscError::Invalid(_))));
    let mut bytes = image();
    both32(
        &mut bytes[CHILD * BLOCK + 68 + 2..CHILD * BLOCK + 68 + 10],
        95,
    );
    let (mut fs, _, _) = mount(bytes).unwrap();
    assert!(matches!(
        fs.find("ASSETS/MODULE.IRX"),
        Err(DiscError::Invalid(_))
    ));
}

#[test]
fn equivalent_duplicate_identifiers_are_rejected_instead_of_arbitrary_selection() {
    for name in [b"a.bin;1".as_slice(), b"A.BIN;01".as_slice()] {
        let mut bytes = image();
        records(&mut bytes, ROOT + 1, &[record(name, 28, 3, false)]);
        assert!(matches!(mount(bytes), Err(DiscError::Invalid(_))));
    }
}

#[test]
fn unsafe_devices_paths_and_unbounded_traversal_never_escape_the_disc_namespace() {
    let (mut fs, _, _) = mount(image()).unwrap();
    for path in [
        "host:/etc/passwd",
        "cdrom1:/A.BIN",
        "../A.BIN",
        "ASSETS/../../A.BIN",
        "A.BIN;0",
        "A.BIN;32768",
        "A.BIN;1x",
        "A.BIN\0tail",
    ] {
        assert!(fs.find(path).is_err(), "{path:?}");
    }
    assert!(matches!(
        fs.find(&"A".repeat(1025)),
        Err(DiscError::Limit(_))
    ));
    assert!(matches!(
        fs.find(
            &std::iter::repeat_n("ASSETS", 33)
                .collect::<Vec<_>>()
                .join("/")
        ),
        Err(DiscError::Limit(_))
    ));
}

#[test]
fn later_sector_media_failure_is_reported_and_does_not_read_past_the_error() {
    let (mut fs, reads, fail) = mount(image()).unwrap();
    let entry = fs.find("A.BIN;1").unwrap();
    *fail.borrow_mut() = Some(25);
    reads.borrow_mut().clear();
    let mut out = [0xcc; 5000];
    assert!(matches!(
        fs.read_at(&entry, 0, &mut out),
        Err(DiscError::Backend(_))
    ));
    assert_eq!(*reads.borrow(), [24, 25]);
    assert_eq!(
        &out[..2048],
        &(0..2048).map(|i| (i % 251) as u8).collect::<Vec<_>>()
    );
    assert!(out[2048..].iter().all(|&byte| byte == 0xcc));
}

#[test]
fn directory_allocation_limit_is_checked_before_reading_its_declared_payload() {
    struct Sparse {
        bytes: Vec<u8>,
        reads: Rc<RefCell<Vec<u32>>>,
    }
    impl Disc for Sparse {
        fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
            self.reads.borrow_mut().push(lba);
            let start = lba as usize * BLOCK;
            if let Some(bytes) = self.bytes.get(start..start + BLOCK) {
                out.copy_from_slice(bytes);
                Ok(())
            } else {
                Err(DiscError::Backend("unexpected payload read".into()))
            }
        }
        fn sector_count(&self) -> Option<u64> {
            Some(1_000_000)
        }
    }
    let mut bytes = image();
    both32(&mut bytes[16 * BLOCK + 80..16 * BLOCK + 88], 1_000_000);
    both32(
        &mut bytes[16 * BLOCK + 166..16 * BLOCK + 174],
        2 * 1024 * 1024,
    );
    let reads = Rc::new(RefCell::new(Vec::new()));
    let result = DiscFs::new(Box::new(Sparse {
        bytes,
        reads: reads.clone(),
    }));
    assert!(matches!(result, Err(DiscError::Limit(_))));
    assert!(reads.borrow().iter().all(|&lba| lba < ROOT as u32));
}

#[test]
fn descriptor_scan_has_a_hard_work_limit_even_with_valid_boot_descriptors() {
    let mut bytes = image();
    bytes.resize(272 * BLOCK, 0);
    both32(&mut bytes[16 * BLOCK + 80..16 * BLOCK + 88], 272);
    for lba in 17..272 {
        bytes[lba * BLOCK..(lba + 1) * BLOCK].fill(0);
        bytes[lba * BLOCK + 1..lba * BLOCK + 6].copy_from_slice(b"CD001");
        bytes[lba * BLOCK + 6] = 1;
    }
    assert!(matches!(mount(bytes), Err(DiscError::Limit(_))));
}
