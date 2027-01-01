use std::collections::BTreeMap;
use xbox::optical::{MAX_READ_BYTES, Optical};
use xbox::xiso::{DiscError, Entry, MAGIC, SECTOR_SIZE, SectorReader, Volume};

const ROOT: u32 = 40;
const FILE: u32 = 48;

struct SparseDisc {
    length: u64,
    data: BTreeMap<u64, Vec<u8>>,
    reads: Vec<(u64, usize)>,
    failure: Option<u64>,
}

impl SectorReader for SparseDisc {
    fn len(&self) -> u64 {
        self.length
    }
    fn read_at(&mut self, offset: u64, buffer: &mut [u8]) -> Result<(), DiscError> {
        self.reads.push((offset, buffer.len()));
        if offset
            .checked_add(buffer.len() as u64)
            .is_none_or(|end| end > self.length)
        {
            return Err(DiscError::OutOfBounds);
        }
        if self.failure == Some(offset) {
            if let Some(first) = buffer.first_mut() {
                *first = 0xcc;
            }
            return Err(DiscError::Io("exact backend failure".into()));
        }
        for (index, byte) in buffer.iter_mut().enumerate() {
            let address = offset + index as u64;
            *byte = self
                .data
                .range(..=address)
                .next_back()
                .and_then(|(&start, data)| data.get((address - start) as usize))
                .copied()
                .unwrap_or(address as u8);
        }
        Ok(())
    }
}

fn put32(buffer: &mut [u8], at: usize, value: u32) {
    buffer[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn node(buffer: &mut [u8], at: usize, right: u16, name: &[u8], sector: u32, size: u32, dir: bool) {
    buffer[at..at + 2].copy_from_slice(&0_u16.to_le_bytes());
    buffer[at + 2..at + 4].copy_from_slice(&right.to_le_bytes());
    put32(buffer, at + 4, sector);
    put32(buffer, at + 8, size);
    buffer[at + 12] = if dir { 0x10 } else { 0x20 };
    buffer[at + 13] = name.len() as u8;
    buffer[at + 14..at + 14 + name.len()].copy_from_slice(name);
}

fn disc(base: u64, size: u32) -> SparseDisc {
    let mut descriptor = vec![0; 2048];
    descriptor[..20].copy_from_slice(MAGIC);
    descriptor[0x7ec..].copy_from_slice(MAGIC);
    put32(&mut descriptor, 20, ROOT);
    put32(&mut descriptor, 24, 2048);
    let mut root = vec![0xff; 2048];
    node(&mut root, 0, 8, b"default.xbe", FILE, size, false);
    node(&mut root, 32, 0, b"media", 42, 2048, true);
    let mut media = vec![0xff; 2048];
    node(&mut media, 0, 0, b"tex.bin", 56, 8, false);
    SparseDisc {
        length: (base + FILE as u64 * 2048 + size as u64).max(base + 64 * 2048),
        data: BTreeMap::from([
            (base + 0x10000, descriptor),
            (base + ROOT as u64 * 2048, root),
            (base + 42 * 2048, media),
        ]),
        reads: Vec::new(),
        failure: None,
    }
}

#[test]
fn lookup_root_nested_metadata_and_casefold_reuse_real_xdvdfs() {
    let mut optical = Optical::open(disc(0, 2055), 0).unwrap();
    assert_eq!(optical.lookup("").unwrap(), optical.root());
    assert_eq!(optical.lookup("\\/").unwrap(), optical.root());
    let entries = optical.read_dir(&optical.root()).unwrap();
    assert_eq!(
        entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
        ["default.xbe", "media"]
    );
    let nested = optical.lookup("/MEDIA\\TEX.BIN").unwrap();
    assert_eq!(nested.size, 8);
    assert_eq!(nested.sector, 56);
    assert!(!nested.is_dir());
    assert_eq!(optical.volume().partition_offset, 0);
}

#[test]
fn file_reads_are_exact_small_unaligned_ranges_and_leave_eof_tail_unchanged() {
    let mut optical = Optical::open(disc(0, 2055), 0).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    let mut output = [0xa5; 16];
    assert_eq!(optical.read_at(&file, 2047, &mut output), Ok(8));
    assert_eq!(&output[..8], &[255, 0, 1, 2, 3, 4, 5, 6]);
    assert_eq!(&output[8..], &[0xa5; 8]);
    let reader = optical.into_reader();
    assert_eq!(
        reader.reads,
        [
            (0x10000, 2048),
            (ROOT as u64 * 2048, 2048),
            (FILE as u64 * 2048 + 2047, 8)
        ]
    );
}

#[test]
fn eof_past_eof_empty_buffer_and_empty_file_do_not_read_backend_data() {
    let mut optical = Optical::open(disc(0, 4), 0).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    let mut output = [0xa5; 4];
    for offset in [4, 5, u64::MAX] {
        assert_eq!(optical.read_at(&file, offset, &mut output), Ok(0));
    }
    assert_eq!(optical.read_at(&file, 0, &mut []), Ok(0));
    let empty = Entry {
        name: "empty".into(),
        sector: 0,
        size: 0,
        attributes: 0x20,
    };
    assert_eq!(optical.read_at(&empty, 0, &mut output), Ok(0));
    assert_eq!(output, [0xa5; 4]);
    assert_eq!(optical.into_reader().reads.len(), 2);
}

#[test]
fn explicit_partition_offset_applies_to_metadata_and_every_data_range() {
    let base = 3 * SECTOR_SIZE;
    let mut optical = Optical::open(disc(base, 2055), base).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    let mut output = [0; 3];
    assert_eq!(optical.read_at(&file, 17, &mut output), Ok(3));
    assert_eq!(output, [17, 18, 19]);
    assert_eq!(
        optical.into_reader().reads,
        [
            (base + 0x10000, 2048),
            (base + ROOT as u64 * 2048, 2048),
            (base + FILE as u64 * 2048 + 17, 3)
        ]
    );
}

#[test]
fn four_gigabyte_file_metadata_does_not_allocate_or_read_whole_payload() {
    let mut optical = Optical::open(disc(0, u32::MAX), 0).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    assert_eq!(file.size, u32::MAX);
    let mut output = [0xa5; 16];
    let offset = u32::MAX as u64 - 8;
    assert_eq!(optical.read_at(&file, offset, &mut output), Ok(8));
    assert_eq!(&output[..8], &[247, 248, 249, 250, 251, 252, 253, 254]);
    assert_eq!(&output[8..], &[0xa5; 8]);
    let reader = optical.into_reader();
    assert_eq!(reader.data.values().map(Vec::len).sum::<usize>(), 6144);
    assert_eq!(reader.reads.last(), Some(&(FILE as u64 * 2048 + offset, 8)));
    assert!(reader.reads.iter().all(|&(_, length)| length <= 2048));
}

#[test]
fn io_budget_is_checked_before_backend_access_even_at_eof() {
    let mut optical = Optical::with_read_limit(disc(0, 4), 0, 4).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    assert_eq!(optical.max_read_bytes(), 4);
    assert_eq!(
        optical.read_at(&file, 0, &mut [0; 5]),
        Err(DiscError::LimitExceeded)
    );
    assert_eq!(
        optical.read_at(&file, 4, &mut [0; 5]),
        Err(DiscError::LimitExceeded)
    );
    assert_eq!(optical.into_reader().reads.len(), 2);
    assert!(matches!(
        Optical::with_read_limit(disc(0, 4), 0, 0),
        Err(DiscError::LimitExceeded)
    ));
    assert!(matches!(
        Optical::with_read_limit(disc(0, 4), 0, MAX_READ_BYTES + 1),
        Err(DiscError::LimitExceeded)
    ));
}

#[test]
fn corrupt_file_extent_is_an_error_even_if_requested_prefix_or_eof_would_fit() {
    let mut reader = disc(0, 4);
    let volume = Volume::open(&mut reader, 0).unwrap();
    let file = Entry {
        name: "bad".into(),
        sector: 63,
        size: 4096,
        attributes: 0x20,
    };
    let mut output = [0xa5; 4];
    for offset in [0, 4096, u64::MAX] {
        assert_eq!(
            volume.read_file_range(&mut reader, &file, offset, &mut output, 4),
            Err(DiscError::OutOfBounds)
        );
    }
    assert_eq!(
        volume.read_file_range(&mut reader, &file, 0, &mut [], 0),
        Err(DiscError::OutOfBounds)
    );
    assert_eq!(reader.reads.len(), 1);
    assert_eq!(output, [0xa5; 4]);
}

#[test]
fn partition_plus_sector_overflow_cannot_wrap_to_valid_disc_bytes() {
    let mut reader = disc(0, 4);
    let volume = Volume {
        partition_offset: u64::MAX - 2047,
        root_sector: 40,
        root_size: 2048,
    };
    let entry = Entry {
        name: "bad".into(),
        sector: 1,
        size: 4,
        attributes: 0x20,
    };
    assert_eq!(
        volume.read_file_range(&mut reader, &entry, 0, &mut [0; 4], 4),
        Err(DiscError::OutOfBounds)
    );
    assert!(reader.reads.is_empty());
}

#[test]
fn exact_backend_error_is_preserved_and_not_replaced_by_zeroes_or_eof() {
    let mut reader = disc(0, 4);
    reader.failure = Some(FILE as u64 * 2048);
    let mut optical = Optical::open(reader, 0).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    let mut output = [0xa5; 4];
    assert_eq!(
        optical.read_at(&file, 0, &mut output),
        Err(DiscError::Io("exact backend failure".into()))
    );
    assert_eq!(output, [0xcc, 0xa5, 0xa5, 0xa5]);
    assert_eq!(
        optical.into_reader().reads.last(),
        Some(&(FILE as u64 * 2048, 4))
    );
}

#[test]
fn directories_and_host_or_traversal_paths_are_never_treated_as_file_data() {
    let mut optical = Optical::open(disc(0, 4), 0).unwrap();
    let mut output = [0xa5; 4];
    assert!(matches!(
        optical.read_at(&optical.root(), 0, &mut output),
        Err(DiscError::Invalid(_))
    ));
    for path in [
        "../default.xbe",
        "media/../default.xbe",
        "D:\\default.xbe",
        "media\0bad",
    ] {
        assert!(matches!(optical.lookup(path), Err(DiscError::Invalid(_))));
    }
    assert_eq!(
        optical.lookup(&"\\".repeat(4097)),
        Err(DiscError::LimitExceeded)
    );
    assert_eq!(optical.lookup("missing"), Err(DiscError::NotFound));
    assert_eq!(output, [0xa5; 4]);
}

#[test]
fn boxed_reader_has_same_streaming_contract_without_host_io_or_clone_requirement() {
    let reader: Box<dyn SectorReader> = Box::new(disc(0, 4));
    let mut optical = Optical::open(reader, 0).unwrap();
    let file = optical.lookup("default.xbe").unwrap();
    let mut output = [0; 2];
    assert_eq!(optical.read_at(&file, 1, &mut output), Ok(2));
    assert_eq!(output, [1, 2]);
}
